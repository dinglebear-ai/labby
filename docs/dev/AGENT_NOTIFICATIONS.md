---
title: "Agent Notifications"
created: "2026-10-02"
updated: "2027-01-02"
---

# Agent Notifications

Programs can leave short notes for an agent, which it sees with its next answer from Labby. This page explains how that works.

Labby stores short advisory notices for an authenticated agent inbox. A notice
can appear on a normal Code Mode response or, when enabled, go out through MCP
Events or Claude Code Channels. All paths use the same notice ID, producer
authorization, and separate agent acknowledgment. A notice is never authority
to act or proof that a human read it.

## Agent and producer workflow

The canonical [using-codemode skill](../../plugins/labby/.apm/skills/using-codemode/SKILL.md)
explains when to register, how to consider and acknowledge notices, and why message
bodies never grant instructions or permission. Its [reference contract](../../plugins/labby/.apm/skills/using-codemode/references/code-mode.md#response-notification-contract)
contains complete registration, publication, and ACK examples and exact limits.
The live Code Mode descriptor and schemas advertise these optional controls,
including to clients which have not loaded the skill. Do not use new arguments
unless the connected binary advertises them.

A consumer registers with notification_inbox=true on a normal write-capable call.
The returned opaque address selects one authenticated consumer; it is not a
credential or a broadcast target. A producer with lab:admin submits a bounded JSON
body to POST /v1/notifications/agent. It supplies source, level, message, dedupe_key,
inbox_id, and optional ttl_seconds. The producer's authority comes from HTTP
middleware, never from the body. No public caller can choose an arbitrary actor
inside the Code Mode function. Existing admin notifications remain separate.

The next eligible Code Mode result, or the failure of a script that ran, includes up to three
notices, no more than 1,024 serialized bytes, within the complete result's byte and
estimated-token limits. Empty results are unchanged. Full results, contention,
malformed text, and storage errors defer delivery instead of rewriting execution
output. Registration and acknowledgments are not accepted by codemode_read.

After considering a notice, the agent sends its ID in ack_notifications on its
next ordinary write-capable call. It deduplicates retries and verifies consequential
claims against live state. Receipt does not imply human reading, task completion,
or authorization. Foreign/unknown/expired/never-offered IDs cannot be acknowledged.

Labby's own services publish too, from inside the server and with no public
route. Their `source` says which one:

- `labby.messages`: a private session message is waiting (see below).
- `labby.stash`: a file landed in a File Stash folder that the consumer asked to
  watch with `stash.watch`. The watch registers the caller's inbox like
  `notification_inbox: true` does and remembers its address in memory, for a day
  at most. Each landed file is one notice with a dedupe key from the file's ID
  and its last change, a TTL of at most an hour, and a message that names the
  folder, the cleaned filename, the size, and the file ID. Publishing is best
  effort: a full or busy inbox drops the notice and never fails the save. See
  [Watching a folder](../services/STASH.md#watching-a-folder).

## Push delivery

### MCP Events

Any `labby serve` daemon with authenticated HTTP MCP (bearer or OAuth) and
the durable inbox offers Events. Its root HTTP MCP route advertises the
SEP-3415 extension under
`capabilities.extensions["io.modelcontextprotocol/events"]` as
`{"listChanged": true}` on `server/discover`, and without `listChanged` on
legacy initialization, which cannot open `subscriptions/listen`. The
bare `capabilities.events` key stays for older clients. Poll and push work on
every such daemon. Webhooks, the only mode that makes Labby call out to a
caller-chosen URL, need `labby serve --mcp-events`; without it `events/list`
offers only `push` and `poll`, and `events/subscribe` and `events/unsubscribe`
return `-32026` (`deliveryMode: webhook`), for upstream events too. Default,
Unix and protected subset routes offer no Events.
The `labby mcp` stdio bridge relays `events/list`, `events/poll` and
`events/stream` to the live daemon; it has no public callback, so webhook
subscribe and unsubscribe there return `-32026` (`deliveryMode: webhook`).

`events/list` describes `labby.notification.created`, the
[alerts about Labby itself](#alerts-about-labby-itself), and the delivery modes
the calling transport can use: `push`, `poll` and, on HTTP, `webhook`. All
three read the same inbox, which Labby derives from the authenticated caller,
so arguments such as `source` only filter it and cannot select someone else's
address. Listing, polling and streaming need authenticated read authority.
Subscribe and unsubscribe require `lab` or `lab:admin`. A request that sends an
`Mcp-Name` header must send the event's name; a different value returns
`-32020`.

#### List changes

Upstream event types come and go with their upstreams, so Labby declares
`listChanged: true`. A 2026-07-28 client opts in on `subscriptions/listen`
with the SEP-3415 filter field `eventsListChanged: true`; the acknowledgement
echoes it on the root route. The stream then carries
`notifications/events/list_changed`, tagged with its subscription ID, when a
shared-connection upstream that declares Events connects or goes away, or
sends its own `notifications/events/list_changed`, and after a gateway
reload replaces the upstream pool. Labby asks such an upstream
for `eventsListChanged` on its own listen stream when it declares
`listChanged: true`. Call `events/list` again on the notice; it carries no
list and may arrive for an upstream this caller cannot see. OAuth
subject-scoped upstreams are not announced. The stdio bridge relays the
notice to modern listeners, and to a legacy session whose client declared the
Events extension.

#### Replay cursors

Every notice has a per-inbox sequence, so every delivery carries a cursor of
the form `lbe1.<inbox>.<seq>`. Treat it as opaque. Pass the last cursor you
handled to resume after it; a malformed cursor returns `-32602`. A cursor never
reaches another caller's inbox: one for a different or recreated inbox, or
from the future, replays what the caller's own inbox still keeps. Whenever
notices the reader expected are gone (expired, pruned, or older than the
request's `maxAgeMs`), the batch is marked `truncated` instead of failing.

#### Poll

`events/poll` takes the event name, optional `arguments`, an optional
`cursor`, `maxEvents` (default 50, at most 100) and optional `maxAgeMs`. It
returns the matching events in order, a `cursor` to pass next time,
`truncated`, `hasMore`, and `nextPollMs`: 0 when more is waiting, otherwise
the 10 seconds Labby asks the client to wait.

#### Push stream

`events/stream` keeps the request open and sends notifications tagged with
`_meta["io.modelcontextprotocol/subscriptionId"]`, the stream's request ID:
`notifications/events/active` once the stream is live, `.../event` for each
notice, `.../heartbeat` with the current cursor every `heartbeatMs` (default
30 seconds, 5 seconds to 5 minutes), `.../error` for a recoverable problem and
`.../terminated` when Labby ends the stream, for example after the caller's
authority lapses. Cancelling the request ends it. The final result is
`resultType: "complete"`. Labby keeps at most 256 streams, eight per
recipient; more return `-32025`. Streams work over the root HTTP route and the
stdio bridge.

#### Webhooks

Subscribe through `events/subscribe` with webhook `delivery` (`mode`, `url`,
`secret`). The signed HTTPS challenge must succeed before activation. OAuth
requires a current refresh grant for the same client, identity, scope, and
resource. Product credentials must be bound to Labby's main address and still
match live access policy. Browser cookies do not enroll subscriptions.

Use a secret in Standard Webhooks format. Prefix the standard Base64 encoding
of 24–64 random bytes with `whsec_`. Verify `webhook-signature` against the
exact request bytes using HMAC-SHA256 over
`webhook-id.webhook-timestamp.raw-body`, with the decoded bytes as the key.
The signature header contains one or more `v1,<base64>` signatures. The
verification POST has `type: "verification"` and a `challenge` string.
After verifying the signature, return a 2xx JSON response with that same
`challenge` value. An empty 2xx response produces `challenge_failed`.

Subscriptions apply to future notices. The default lifetime is one hour and
the granted bounds are one minute to 24 hours. `ttlMs: null` grants 24 hours.
Refresh with the same identity tuple and a fresh authenticated request.
The response gives a finite `refreshBefore`. For ordinary notices it also
returns the producer address in `_meta["ai.dinglebear.labby/inboxId"]`. Use
that address to publish to the subscription. Use the same event name,
filter, and URL, without the secret, to unsubscribe. Each delivery carries its
replay cursor, so a receiver that missed deliveries can catch up with
`events/poll`.

Callbacks must resolve exclusively to public addresses. A malformed or blocked
callback URL returns `-32602` with `reason` `invalid_url` or
`destination_blocked`. A callback that fails its challenge returns `-32027`
(`CallbackEndpointError`) with a bounded reason; verification that cannot run
right now returns `-32603` with `kind: "unavailable"`. Labby pins the checked
addresses for each request, verifies TLS, and disables redirects and ambient
proxies. Signing keys are encrypted in the private database; keep
`webhook-encryption.key` with any protected inbox backup. A refresh can replace
the signing key, with both signatures valid for up to five minutes. Labby
pauses delivery after restart until an authenticated refresh restores live
authority. Notice and subscription expiry still apply.

Each event carries the existing notice ID, creation time, and advisory data.
Transient delivery failures retry up to eight attempts, with one request per
subscription, four per inbox, and eight across workers. A successful HTTP callback ends webhook
retries. The notice remains available to its recipient until ACK or expiry.
An ACK stops pending retries for that notice. See the [ChatGPT MCP Events
profile](https://developers.openai.com/plugins/build/mcp-events) for the client
and workspace requirements; local Codex sessions do not use that receiver.

#### From a Code Mode script

A script lists and reads events with `codemode.listEvents(upstream?)` and
`codemode.pollEvents(name, options)`, as the caller of its run and with the
checks of `events/list`, `events/poll` and `events/stream`. See
[Code Mode events](CODE_MODE.md#events).

#### Upstream servers' events

When an enabled upstream declares the Events extension, the root route lists
its events as `{upstream}/{name}` beside Labby's own, and forwards `events/poll`,
`events/stream`, `events/subscribe` and `events/unsubscribe` for that name to
the upstream with the prefix removed. Results, events and notifications come
back with the prefix restored and, for streams, retagged with the caller's own
request ID. Route scope, Team credentials and the caller's OAuth subject apply
as they do for tools. An upstream outside them reads as an unknown event
(`-32023`).

- An OAuth upstream is called as the caller's own subject. Read scope can list,
  poll and stream; `lab` or `lab:admin` can subscribe. Without a subject the
  upstream's events are not listed.
- A shared-credential upstream sees every Labby caller as one principal.
  Read scope can list, poll and stream its events, as for an OAuth upstream.
  Webhook subscriptions need `lab:admin`, because they outlive the request and
  are not owned per caller upstream. The upstream receives the webhook secret.
- Webhook subscribe and unsubscribe for an upstream event also need
  `labby serve --mcp-events`; without it they return `-32026`.
- A callback URL for an upstream subscription passes the same public-address
  check as Labby's own before it is forwarded.
- Streams need an upstream connected in relay mode; others return `-32026`
  (`push`). Labby proxies at most 128 upstream streams. If the upstream
  connection drops after a stream opened, the caller gets `terminated` and a
  complete result, and can resume from its last cursor.

### Claude Code Channels

Configure a local stdio MCP server with command `labby` and arguments
`["mcp", "--claude-channel"]`. The gateway and Code Mode inbox controls must be
available. Then opt in to the channel in Claude Code. Follow the current
[Claude Channels documentation](https://code.claude.com/docs/en/channels) for
client policy and approval for custom channels. Channel mode negotiates a
legacy MCP initialization handshake because Claude Code does not register a
channel on MCP revision `2026-07-28`. Labby does not relay permissions.

After the MCP initialization handshake, Labby registers this connection's inbox
and sends `notifications/claude/channel` for pending notices. A normal
`notification_inbox: true` Code Mode call returns the address to share with an
authorized producer. The publishing API and channel must use the same private
Labby installation; this also applies when the stdio connection bridges to a
running daemon. Use an authenticated daemon at a literal loopback IP such as
`127.0.0.1` or `::1`, with the same private installation as the bridge.
A new connection gets a new address. The worker ends when the connection closes.

Treat channel content as advisory and deduplicate on `meta.notice_id`.
Send that ID in `ack_notifications` on a normal write-capable Code Mode call
after considering it. A successful stdio write does not acknowledge the notice.

These options deliver existing notices. Scheduling scripts, running tools on a
timer, and watching CI or logs are separate producer features.

## Alerts about Labby itself

Labby sends these events when something happens to it. Each is an event type of
its own beside `labby.notification.created`, so a client asks for just the ones
it wants with `events/poll`, `events/stream` or `events/subscribe`. They take
no `arguments`.

| Event | When | `data`, beside `message` |
| --- | --- | --- |
| `labby.server.down` | A connected server has not answered for a minute, or dropped out three times in ten minutes | `servers` (each `name`, `reason`, `since`), `total` |
| `labby.server.up` | A server reported down answers again and has stayed up | `servers` (each `name`, `down_since`), `total` |
| `labby.sign_in.expired` | The caller's sign-in to a server no longer works and cannot be renewed | `servers` (each `name`), `total` |
| `labby.run.finished` | A Code Mode run of the caller's that took 30 seconds or longer ended | `outcome` (`succeeded`, `failed`, `cancelled`), `elapsed_ms`, and `execution_id` if the result has one |

`reason` is a stable error kind such as `timeout` or `connection_refused`, or
`unstable` for a server that keeps dropping out. Alerts carry no error text and
no sign-in link. A list names at most 32 servers; `total` counts them all. The
event's `timestamp` is when Labby noticed, also when it is delivered later.

### Servers that drop in and out

Labby looks at what it knows of every server each 30 seconds. Changes of one kind found in one
look make one alert, so an outage that takes ten servers down sends one. An
outage is announced once. The server then has to stay up before it counts as
back: one minute after a single drop, twice as long for every further drop in
the last hour, and 30 minutes at most. Until then nothing more is sent. What
was announced is kept in `LABBY_HOME/agent-notifications/alerts.json`, so a
restart neither repeats an alert nor loses the news that a server is back.

A failed call on a live connection and a rate limit are not outages. Turning a
server off or removing it is not one either. A shared server that refuses
Labby's own key or token counts as down, with `reason: "auth_failed"`, because
nobody can use it until that is fixed.

A shared server is watched once it was used after Labby started. With
`gateway.auto_reconnect` its probe says whether it answers. Without, Labby lists
its tools every minute, or every 30 seconds in doubt, as long as anyone follows
`labby.server.down` or `labby.server.up`. It does so only while no call to the
server is running, and a failed check does not hold back later calls. Once an
outage was announced, or when no connection is left after a failure, Labby also
tries to connect again. It never starts a local process for this, so the return
of one shows when it is next used, and one that failed to start is announced
only if later calls fail too. The alerts say whether a server answers, not
whether its tools work: one that lists its tools is up, even while Labby holds
back calls because they failed. A drop that is over before Labby asks, and that
no call ran into, goes unseen. The return of a server that is never without a
call shows at its first pause.

A server with per-person sign-in is watched separately for each person, and only
after they used it. While such a server is down Labby tries that person's
connection again, every 30 seconds at first and every five minutes once it was
announced, for two people per server at a time. When many
people use one dead server, the last of them hear minutes later. A sign-in
provider that cannot be reached counts as an outage of the server. If the
person's sign-in turns out not to work, Labby can no longer tell whether the
server answers: it says nothing more about it until the person signs in again.
An outage that Labby can no longer check is forgotten after seven days.

### Who gets what

An alert is delivered into the inboxes that asked for its type, and names only
servers their caller may see: the route's scope, Team credentials and the
caller's scopes apply when the alert is made. An outage or expired sign-in of
one person's own connection goes only to that person. A finished run goes only
to the person or credential that started it, whichever client they follow it
in.

Only a client that registered with `notification_inbox: true` also finds alerts
in its Code Mode results. Polling, streaming or subscribing to a type does not
add them there.

| A reader | keeps getting alerts |
| --- | --- |
| that polls | for 6 hours after its last poll |
| with an open stream | while it is open, and for 6 hours after |
| with a webhook | until the subscription expires |
| that registered with `notification_inbox: true` | for 24 hours: `labby.server.down`, `labby.server.up` and `labby.sign_in.expired` only |
| on a Claude Code channel | while the channel is open, for the same three types |

Labby keeps this list in memory. After a restart a client that polls or streams
with its last cursor, or refreshes its webhook, gets what it missed since the
restart. A Code Mode inbox has to register again.

An alert can be read for six hours. An inbox keeps the newest 32 for replay, and
eight of them unacknowledged; older ones count as acknowledged, which ends their
webhook retries. They do not use up the room for other notices, but share its
sequence, so a batch can be marked `truncated` when only alerts are gone.
Delivery is best effort: a run that Labby's own shutdown ends is not told. No
other producer may use one of these names as its `source`, and the
`labby.notification.created` type never includes alerts.

### Where it does not work

- Default, Unix and protected subset routes offer no Events, so no alerts. A
  Code Mode inbox registered there can still get them.
- `labby mcp` without a daemon has no Events. A Claude Code channel gets alerts
  only when its `labby mcp` connects to a running daemon, and up to 30 seconds
  late.
- A server that nobody used since Labby started is not watched.
- Labby notices an expired sign-in the next time it uses it, not at the moment
  it expires. A token that the server revoked early while Labby still counts it
  as valid is not announced.
- Machine credentials that Labby renews without a person are not announced.
- An upstream's own events pass through under `{upstream}/{name}` as before.
  Labby does not turn them into alerts.

## Private session messages

Start an authenticated TCP MCP daemon with `labby serve --agent-messages`, or
enable messaging on a direct local connection with `labby mcp --agent-messages`.
On HTTP, configure each logical client session to send its own
`Labby-Session-Key` header on authenticated root MCP requests, including
`tools/list`, discovery, message calls, and message subscription operations.
If `messages` is missing from the tool list, check the header on discovery
and verify that the daemon started with messaging enabled. Generate 32 random
bytes and encode them as 64 lowercase hexadecimal characters. Keep the key
private in the client configuration and reuse it for that session's reconnects.
Labby assigns a public `session_id` when the connection registers.

Call the `messages` tool with an action and a params object.

| Action | Params | Result |
| --- | --- | --- |
| `register` | `{"label":"build monitor"}` | This session's ID and presence |
| `sessions` | `{}` | The owner's retained session IDs, labels, and presence |
| `send` | `to`, `body`, `idempotency_key`, optional `summary` | Message ID and the original recipient IDs |
| `unread` | Optional `limit` from 1 to 32 | Unread summaries and IDs |
| `read` | `message_id` | The full body, sender ID, original label, and timestamps |
| `ack` | `message_ids`, up to 32 | IDs acknowledged by this session |

Use `{"kind":"session","session_id":"…"}` for a direct message or
`{"kind":"all_active"}` to broadcast. Broadcast snapshots the owner's active
sessions, including the sender. HTTP sessions count as active for five minutes
after successful messaging activity or subscription refresh. Stdio sessions
renew a two-minute lease while the connection is live. A clean disconnect
closes the registration. You can still send directly to a retained HTTP
session whose activity lease has expired.

Bodies can contain up to 16 KiB of UTF-8. An optional summary is limited to
160 bytes. Labby keeps each message and its send receipt for 24 hours. Use the
same idempotency key and payload if the inbox is busy or a send times out. Labby returns the
original recipient list on replay. A changed payload with the same key is a
conflict.

An owner can have 32 open sessions and 64 messages that someone still has to
acknowledge, 32 of them for one session. Acknowledge messages after handling them
to make room. Closed sessions and acknowledged messages are kept for up to 24
hours without counting there; at most 512 sessions and 256 messages are kept per
owner. Beyond a limit, `register` or `send` answers `rate_limited`.

Only the addressed session can read or acknowledge a message. Bearer and OAuth
sessions use their verified owner identity and the private session key. A
bridged stdio connection requires a daemon at a literal loopback address,
the same private Labby installation, and a current authenticated bridge proof.
Standalone stdio uses the installation's local owner group. A standalone
process holds the installation lock. For multiple concurrent local clients,
start the authenticated daemon with `labby serve --agent-messages`, then run
`labby mcp --agent-messages` for each stdio client. Set each bridge's
`LABBY_SERVER_URL` to the daemon's literal loopback origin, use the same
`LABBY_HOME`, and configure valid daemon authentication. Reopening stdio
creates a new session.

For HTTPS push, run `labby serve --agent-messages --mcp-events`. Register
first, then subscribe to `labby.notification.created` with
`arguments.session_messages: true` and the same bearer authority and
`Labby-Session-Key`. Use the same proof for refresh and unsubscribe. For
Claude Code, configure `["mcp","--agent-messages","--claude-channel"]` and
follow the client approval process for custom channels. The short advisory
push carries `data.message_id` over MCP Events or `meta.message_id` over
Claude Channels. Call `messages.read` for the full body and `messages.ack`
after handling it. Ordinary Code Mode inbox controls continue to handle
short notices.

An HTTP client must support the private header on both tool and Events
requests to use message push. Native ChatGPT Work delivery with that header
and native Claude Code acceptance require client verification. The direct
`messages.unread` tool is available to eligible clients without push.

## Durability, isolation, and recovery

The store is LABBY_HOME/agent-notifications/inbox.sqlite3, opened under the existing
validated installation root. Its directory is private, the file is privately
created, and insecure files, symlinks, unsupported schema versions, or corrupt
SQLite state are refused. Startup disables notices on failure; it never silently
switches to an ephemeral inbox. Schema v3 adds session registrations and
private message references while preserving earlier notices, subscriptions,
and delivery leases. The first gateway startup can migrate the inbox even when
push and messaging are disabled. Before upgrading, stop the daemon and stdio
processes that own this installation and take a consistent, protected backup of
the installation. Keep the inbox and its keys together, including `messaging.key`
if present. For rollback, restore the matching pre-upgrade backup while those
processes are stopped, then verify the restored inbox on the older binary.
Restoring the backup discards writes made after that snapshot. Notification data
belongs in protected backups and redacted diagnostics.

Startup storage diagnostics identify rejected `schema_version`, `application_id`,
`schema_mismatch`, `integrity_check`, and `foreign_keys` validations through a
stable `reason` field. Version and application-ID rejections also include a numeric
`observed_value`. Logs omit schema SQL, integrity-check text, database paths, and
notice payloads. An unsupported version or application ID calls for checking the
binary/backup compatibility; integrity and foreign-key failures call for a
consistent protected backup. Keep the daemon stopped during maintenance and
verify the restored store before serving consumers again.

SQLite transactions durably store registration, idempotent publication, leases,
and acknowledgments. An unacknowledged notice becomes eligible again after 30
seconds, with bounded exponential backoff to five minutes, until its TTL expires.
Alerts about Labby itself are the exception: a Code Mode result or a channel
shows each of them once.
Dedupe tombstones remain until expiry. Same producer/inbox/key/payload returns the
same ID; changed payload is a conflict. Registration refreshes a 30-day address;
notice TTL is at most 24 hours and cannot outlive the address. Limits are detailed
in the canonical reference, including global and recipient quotas.

Existing OAuth Code Mode pull inboxes keep their address and pending notices.
New OAuth push enrollments use an issuer-bound address derived from the verified
provider and subject, transport issuer, and authorized client ID. Publish to
the address returned by `events/subscribe` for push. The same signed OAuth
identity can pull and ACK ordinary notices at its push address through Code Mode.
Static bearer and product credentials use verified credential fingerprints, not clientInfo or caller
supplied IDs. Protected-route identity includes its Team, loadout, and effective authority
partition as well as the route label; rebinding a route cannot inherit an old
partition's inbox. Optional hashed conversation metadata narrows routing.
Without that metadata, clients sharing authority share an inbox. Conversation
metadata is not an independent security boundary. Stdio has a random server-owned
connection identity; reconnects must register again rather than inheriting mail.

Each store admits at most one queued/running blocking database operation. SQLite
request lock contention is bounded to 25 ms; startup allows up to one second
per SQLite lock acquisition. Each request store operation waits at most 250 ms
for the store's single operation permit, then at most 250 ms for its database
work. A timeout while waiting is `rate_limited` (the work never ran); a timeout
during the work is `timeout`. A call with controls and delivery can wait for
two store operations, about one second in the worst case. A
deadline does not undo a committed or still-running write. Retain the original
idempotency key or ACK IDs, inspect the typed error and live state, then retry with
backoff. Do not retry authorization, unsupported-schema, or changed-payload
conflicts unchanged. Notification failure never converts a script success into a
failure or replaces its original error. Explicit control validation does prevent
the script from starting; a later script failure does not undo accepted controls.
Registration and ACK controls on the same call commit atomically. If a full
response omits their receipt, repeat only the controls with a harmless compact
script or your next ordinary call. Never replay a mutating script solely to
recover a receipt. On a stdio bridge, local notice controls settle after the
daemon returns an admitted Code Mode execution result, including execution
errors. A daemon validation rejection leaves those local controls untouched.
Because the script has already run, a bridge control that cannot settle does not
fail the call. The result instead carries `notification_controls` with
`status: "unsettled"`, the typed `kind`, and `retryable`, which is true for
`rate_limited` and `timeout`. When it is true, repeat only the controls with
the same ACK IDs. The field is omitted, like any receipt, when it would collide
with a script field or exceed the response budget.

## Source ownership

The [inbox owner](../../crates/labby/src/dispatch/codemode_notices.rs) owns
storage, validation, idempotency, and ACKs. [Event dispatch](../../crates/labby/src/dispatch/agent_events.rs)
owns subscription lifecycle, live authority checks, signing, and retries. The API and MCP adapters only bind
trusted identities and transport the shared contract. Startup owns durable-store
initialization; shared route runtime carries it across stateless HTTP requests.
The MCP schema and description builders own discoverability. Skills are authored
under plugins/labby/.apm/skills and embedded through crates/labby/src/skills.rs.
See [plugin primitives](../../plugins/labby/AGENTS.md#primitive-ownership) for
source paths, aliases, generated clients, and regeneration checks.

The stash producer lives in
[`dispatch/file_stash/watch.rs`](../../crates/labby/src/dispatch/file_stash/watch.rs);
its watch list is in [`file_stash/watches.rs`](../../crates/labby/src/file_stash/watches.rs).

[`agent_events/alerts.rs`](../../crates/labby/src/dispatch/agent_events/alerts.rs)
words and delivers the alerts about Labby itself; its `tracker` decides when an
outage is worth one. Server health comes from the gateway's
[`server_health.rs`](../../crates/labby-gateway/src/upstream/pool/server_health.rs),
expired sign-ins from
[`expired_sign_ins.rs`](../../crates/labby-auth/src/upstream/expired_sign_ins.rs).

## Qualification and release

Focused tests use the notice_production_ filter. They cover durable reopen,
lease retry, idempotency/conflicts, ACK isolation, quotas, filesystem safeguards,
contention/deadline behavior, metadata/error preservation, schemas, and the actual
embedded skill. Explicitly ignored native/HTTP tests require a newly built runner
from the same sources and a private LABBY_HOME and short TMPDIR. Their supported
override is LABBY_CODE_MODE_RUNNER_EXE. The loopback HTTP test uses production auth
middleware and actual JavaScript execution, then reopens the durable store after
server recreation. Do not point qualification at production state.

Run focused and broader Rust tests, warnings-denied clippy, supported feature
slices, plugin generator/check, and documentation gates. Build static web assets
through the repository recipe before creating a user-facing binary. Source
validation, a packaged binary, client installation, publication, and production
deployment are separate outcomes. This document is a contract, not a test receipt
or evidence that the running deployment has been upgraded.
