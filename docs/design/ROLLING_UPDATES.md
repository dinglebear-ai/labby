# Running update preparation and single-master handoff

This describes the current supported preparation path and the work required
before Labby can activate a candidate while protecting ongoing work. It does not
promise a zero-downtime upgrade.

## Current contract

- `labby host update --stage` uses the canonical release installer in a separate,
  private staging directory. The verified receipt, candidate digest, release
  channel and existing binary digest identify one candidate. A subsequent
  staging request may reuse that exact candidate; it does not silently replace a
  different retained stage or modify the live install receipt.
- `labby host update --rolling` additionally contacts the selected installation's
  local Unix control socket. Only the installation owner or root may request
  preparation. The controller checks the exact running binary generation before
  requesting admission changes, uses a bounded transaction ID and deadline,
  and cancels its own lease if it cannot complete a safe handoff.
- The server tracks HTTP request bodies and upgraded connections across their
  lifetimes. Those counts are **observations**, not proof that every detached
  runtime has stopped. A normal full gateway reports unsupported rather than
  closing admission on the strength of those counts alone.
- A quarantine marker is a separate, private local control fence. A candidate
  with a valid marker is held before opening or migrating durable state.
  It cannot report application readiness or release itself. An invalid marker or
  mismatched binary is refused. Offline durable-state recovery neither exports
  nor restores the admission marker or the private control socket.
- The default manual update and native automatic update behavior is unchanged.
  `serve --auto-update --stage-updates` explicitly opts into staging-only
  preparation. It does not replace the running executable or trigger supervisor
  restart.

There is no currently supported automated live activation topology. A stage
and a healthy old server are not evidence of a ready replacement.

The explicit `labby host update --rolling --activate` path has a capability
interlock: both the old and staged build must certify the complete work fence,
application-ready quarantine, and offline recovery. None is currently
advertised, so this operation stages and defers without stopping anything.
The implemented controller targets the canonical root-managed Linux systemd
service first, without custom overrides or an active service watchdog. It
binds the running image to the service PID, maintains one master, commits a
separate stop fence, verifies the supported offline bundle before candidate
startup, and requires actual HTTP readiness plus exact candidate ownership
before recording release intent. This is not a zero-downtime guarantee.

The durable journal records separate old-stop, backup, candidate-ready and
release-intent boundaries. A lost release acknowledgement must not cause a
snapshot restore over possible new writes. Pending transactions block ordinary
installer activation; interrupted or ambiguous transactions require operator
maintenance. The controller never restores the snapshot after either release
intent. The reported last confirmed phase and recovery policy are advisory;
the operator must inspect the actual journal and current admission, because a
failed persistence response may conceal a later durable phase. The journal,
guard and retained backup are not auto-deleted.

The normal standalone TCP listener now attaches a listener-scoped reference to
the actual initialized application state. Each authorized private control
observation evaluates the same readiness predicates as `/ready`, with a
bounded timeout and no public route bypass. An HTTP 200 degraded result is
not ready; missing, replaced or withdrawn listener state is not ready. The
integrated Core provider and Unix-socket topologies are not qualified by this
probe. Application readiness is reported separately from work-settlement
proof, which remains mandatory before a commit, stop or admission release.
A candidate with verified recovery, exact configuration, strict storage and
supported local initialization may attach this same listener-owned predicate
while public ingress remains closed. Legacy or unqualified markers still
hold before application initialization.

The shared gate now has explicit owner registrations for Code Mode,
upstream runtime, agent sessions, automations, terminals and AgentEvents. Local resource
lease pruning, usage pruning and step-journal pruning also retain background
work leases through the actual synchronous or blocking worker lifetime.
These track owned execution but do not yet certify settlement across recovered
or escaped processes, queue handoffs or all startup workers. Relay and the
remaining background workers also require authoritative source coverage.
Local candidate readiness is now a distinct production startup boundary,
not a declaration that any of those owners have settled. The controller
capability remains disabled until the whole handoff is qualified.

## Next qualification boundary

The first intended activation topology is a root-managed standalone Linux
systemd service with the canonical unit, fixed installation root and
executable, no custom drop-ins or service watchdog, and only the explicitly
supported durable bundle. Restricting upstreams or disabling optional services
is not by itself proof: even minimal startup opens Access state, initializes
File Stash/notification stores as selected, schedules storage probes and may
start gateway discovery before the listener binds.

Selected startup effects now have an explicit listener-owned admission queue:
the storage health watch, Skill Library follow reconciler, local skill watcher,
gateway config watcher and initial relay connector start in their original
order for an ordinary daemon. In fenced candidate application startup
these callbacks wait for the exact initial admission release, after marker
retirement; dropping the listener before release drops the held callbacks.
This is a launch boundary, not a settlement claim for spawned workers or
existing relay connections and loans.

Three additional owners now have narrower startup boundaries:

- Git skill sources can publish the configured cached roots locally without
  pruning the cache or starting remote synchronization. Ordinary startup
  preserves its original prune, publication and sync sequence. A future
  quarantined startup refuses a rejected cached publication and holds the
  cache-pruning and synchronization callback. An unchanged root set is not a
  proof of full application readiness or an accounted runtime.
- File Stash can perform its existing local durable recovery independently
  of recurring integrity scrub and janitor admission. Stash remains
  recovering until the local recovery actually succeeds; the owned worker
  waits for explicit release before janitor work. Shutdown cancels a parked
  worker; the startup owner dropping also closes admission and cancels, without
  claiming an async join or settlement. Existing normal initialization starts both as before. This does
  not certify outstanding uploads, preexisting processes or the durable
  coverage of every recovery destination; external Stash roots remain
  unsupported by the bundle.
- AgentEvents still opens its local encrypted store/key before serving.
  Its existing joined delivery worker waits for initial admission or
  cancellation, with no post-cancellation startup. New claims require their
  owning source lease; the lease lasts through local delivery and
  settlement and is retained inside actual blocking SQLite work even when
  the async waiter is cancelled. Prior durable claims, remote/DNS outcomes,
  and unsuccessful settlements need separate proof. The source remains
  unaccounted, including when worker absence has not been qualified. If its
  configured worker cannot register its admission source, delivery is withheld
  and application health reports the unavailable delivery worker.

The gateway's local preparation boundary now supports configured lazy
upstreams for standalone HTTP, with no OpenAPI specs, import off and no
aggregate proxy or integrated Core. It publishes the real lazy pool and
ordinary validated manager configuration, while withholding automatic
upstream recovery until initial admission. The release consumes an exact
configuration and pool-publication generation; a superseded generation is
not armed. The listener owns the asynchronous recovery activation and orders
it with the catalog/upstream notifiers, config watcher and recurring
usage/journal pruning. Ordinary startup preserves eager launch order.
Configured cold discovery, OpenAPI loading and external import remain
outside the preparation boundary. Local catalog, OAuth and durable store
initialization/migrations still require recovery coverage, old upstream
work remains unaccounted, and this is not proof of remote readiness.

AgentHost account and host initialization now retain their actual task
handles across cancelled callers and require owner admission before local
database, key and cleanup work. Shutdown closes startup admission and joins
the owned initialization before examining host state. The ordinary resume
still runs eagerly; the candidate holds resume until admission, without
detaching active migration from its owner. Recovery accounting remains
unknown, including detached provider/usage work and prior durable claims.

A retired upstream pool closes admission to its owned subscription work,
cancels subscription generations and joins those local workers before
connection cleanup. Full pool replacements now transfer the actual retired
generation to a tracked local drain in the publication critical section and
retain the rolling source lease through completion; an interrupted retirement
withdraws source proof. At ordinary process shutdown the manager observes its
configuration mutation and lazy-publication owners with a bounded deadline,
closes the actual pool publication domain, drains the current pool and joins
the retired pool tracker within a bounded grace. Untracked replacement,
interruption or incomplete closure remains unknown even after a late join.
This receipt covers only the existing local closure results; it does not
certify a remote peer's outcome, prior escaped work or all upstream tasks,
and does not account the aggregate UpstreamRuntime source.

The ordinary storage watcher now has an installation-owned launcher,
cancellation and bounded join observation. Actual OS probe threads retain
their leases through timeout or waiter cancellation, and disconnected
observations remain degraded. A strict separate candidate-time storage
observation now runs against the candidate's authenticated inventory
parent directories, root and selected covered File Stash directory before
local initialization. Unknown or missing directories, read-only/full state,
timeout and late results withhold separate private storage proof; actual
probe ownership is retained. This is not write-readiness or a whole-background proof.

Config and local skill watcher bursts defer pending changes while admission
is closed and retain their lease through actual local host/blocking work.
Relay owns local startup retry, account watcher, link workers and detached
tunnel tasks; link publication shares the close admission mutex. Its bounded
join does not force or certify a remote loan outcome. The configured initial
pool and every replacement share upstream admission, with leases held
through direct cold discovery and detached resource connection warmup. Cold
prompt and resource snapshot warmups now acquire before spawning and retain
the same local owner through single-flight queues, bounded listing, and
snapshot publication or failure recording even after a caller stops waiting.
An abnormal owner exit withdraws certainty before releasing the lease;
admission refusal before dispatch is not a failed upstream listing.
This does not certify separately scheduled subscription reconciliation, remote
application completion or settlement of the remaining detached work.
Early candidate quarantine remains unchanged.

The Linux disposable real-process fixture
`crates/labby/tests/rolling_update_runtime.rs` now verifies the actual
configured local gateway, read-only synthetic upstream calls, persisted
snippet/config state, failed live backup while the old process owns the
installation, authenticated offline export, private candidate control with
exact PID/image identity, and refused release while application readiness and
work remain unproven. It verifies marker preservation and restoration of a
known offline fixture edit, then performs an explicit fixture-owner maintenance
restart and exercises the restored state. It uses one compiled image in two
process generations; it is negative qualification, not automatic rolling
activation, old/new release compatibility or complete supervisor qualification.
The first release containing a fully qualified capability cannot roll from a
previous release that lacks that capability.

Before any committed stop, the canonical controller checks the configured
external `LABBY_RECOVERY_KEY_PATH` under the exact service-user environment.
The key availability check opens and checks metadata, not key contents; the
offline state command revalidates and authenticates the actual bundle. State
commands do not load dotenv themselves, so the controller passes the resolved
key path explicitly without forwarding the operator's other environment.
The controller now records the exact authenticated backup manifest digest in
the transaction journal and a version-2 candidate marker, together with the
canonical bundle and external recovery-key path (never key bytes). The
candidate, already holding the installation lifecycle, acquires the separate
bridge-store, browser storage, and existing host config/dotenv writer locks
without reacquiring lifecycle or recursively locking the config reader.
It authenticates the exact manifest bytes, validates payloads, and compares
the current durable file inventory, modes and hashes against that manifest
(excluding the two exact host writer lock placeholders, which are control
files rather than data; existing backup/restore behavior is unchanged)
before any application initialization. A changed/missing/extra file, unknown
storage location, active bridge or invalid authentication withholds the
separate private recovery precondition. The candidate retains those owners
through verified local initialization and the listener's closed admission.
The pre-lock loaded config and dotenv file generation must exactly match the
held authenticated files. Terminal-only Access prepare journals and existing
identity-bearing auth, Access and messaging files are required; first-run
credential generation and external cleanup are not allowed. Strict storage
observation is tied to the same proof owner. On exact marker retirement,
recovery owners are released before the gate opens; an unclear release never
authorizes replay or restore over admitted state. Version-1 markers retain the
pre-initialization hold. A checked backup or storage observation is not
application readiness: the controller requires both separately.

For locally supported standalone configured lazy gateway startup, the
candidate builds its actual local application, manager, access state, stores
and listener with all normal features selected. Existing bearer identity or
an exact same-provider OAuth record (kind, issuer, fingerprint, generation
and existing signing key/SQLite state) is required. Candidate OAuth does
not activate/switch providers, revoke grants, generate signing keys, perform
remote discovery or run periodic auth cleanup until release; Authelia and
other unqualified provider/initialization cases defer. Local covered schema
work remains subject to authenticated rollback. Systemd/public readiness
announcement, AgentHost/Relay, upstream recovery, event delivery and other
startup effects wait for the existing admission latch. The closed listener
refuses normal HTTP including public readiness; private application readiness
uses the actual local state and does not claim remote peer health. Reload
signals are refused while admission is closed; an uncertain detached reload
withdraws background proof. These are local startup boundaries, not source
settlement or a positive automatic handoff.

Quarantined readiness uses exact private application readiness, zero work,
image and listener ownership, not public HTTP through the closed gate.
After exact marker retirement and release acknowledgment, the controller
checks public readiness on that same generation. An unverified post-release
result is recovery-required and never authorizes restoration over possible
new writes.

### Durable rolling generation

The installation now records a private generation journal before opening
runtime stores. Initial qualification requires a newly created installation
identity and an exact fresh local inventory (only config, lifecycle/control
and log placeholders; existing runtime/identity data or external state
destinations refuse that baseline). An erased or manually replaced
installation is not a supported way to clear legacy work. A missing journal
on an existing installation, an open/fenced-but-not-settled predecessor,
unclean restart or mismatched transaction/image is unknown. A malformed or
unreadable receipt that cannot be safely invalidated may refuse startup rather
than leave a potentially stale clean receipt usable.

Every source must have both a known generation baseline and complete,
source-specific admission and settlement evidence before contributing to
the common gate. Explicit unknown is sticky within that generation. An
ordinary successful return or dropped registration is not a shutdown
receipt. After exact zero-work commit, the old generation durably records a
fence bound to the transaction and candidate image before acknowledging stop.
Only after actual shutdown settlement from every owner (and no unknown or
remaining leases) may it record Settled; the controller verifies this exact
service-user receipt after stopping before taking the authenticated backup.
A failure after the stop requires recovery, not an invented clean baseline.
A committed cancel must durably reopen the generation before reopening
admission. A candidate consumes only the exact authenticated Settled
predecessor matching the controller transaction and old/new image.

An ordinary shutdown with an already known and fully accounted idle
generation may instead durably fence a distinct maintenance transaction
before teardown. It cannot reopen admission mid-shutdown, and holds actual exclusive local
bridge admission through settlement. Only real
all-owner shutdown receipts make it Settled. Exact same-image restart from
that receipt preserves the known baseline; maintenance receipts cannot
authorize a rolling controller or a different-image update. Busy/unqualified
ordinary shutdown remains available, with unknown baseline rather than a
false clean record. No legacy history is reset automatically.

### Remaining dependencies for the existing full-feature gateway

The initial and replacement upstream pools now share the exact installation
admission owner. This closes the first-pool call-permit gap, not the remaining
runtime ownership gaps. Do not change the installation's feature set to make
its work appear absent. In particular, authenticated standalone HTTP mounts
AgentHost and Relay independently of the selected service list.

Qualification order:

1. Establish a generation-scoped owner census covering every admitted work
   path, including detached and prior-generation work. Unknown or missing
   evidence must prevent a drained observation.
2. Own and settle Relay's local retry, link, tunnel and hub tasks. Remote
   loans and tunnel outcomes need authoritative terminal evidence bound to
   their exact generation, or remain unknown.
3. Own storage probes, file and skill watchers, Git/follow reconciliation,
   notifications, File Stash recovery and uploads, browser work, and other
   background tasks through completion. Coalesced catalog notification
   batches retain admission through actual local fanout and defer queued
   changes while closed. File Stash hygiene retains the work lease through
   actual blocking database/filesystem workers; a busy SQLite checkpoint
   cannot count as settled. Selected File Stash now has an independent local
   shutdown receipt: close admission, join its recovery/janitor, wait for
   actual local work (including owned blocking workers), checkpoint, and
   observe no pending durable recovery/upload rows. Timeout or incomplete
   evidence withdraws background proof; external Stash roots and remote
   send outcomes remain unqualified. OAuth periodic record cleanup now
   cooperatively stops before a new batch, retains its source lease in the
   actual SQLite worker, and explicitly joins or reports uncertainty at a
   bounded deadline. Hosted native config/skill watchers, follow ticks,
   usage/journal pruners and peer notifier consumers now share cooperative
   owned lifetimes; native callbacks close before final queued events are
   observed, and admitted blocking work is not canceled to claim idle.
   Catalog flush admission closes after producer joins. Actual browser
   initialization and detached audit work withdraw background proof;
   configured or changed Git sources do so before effects. These component
   receipts alone cannot establish complete BackgroundWorkers census,
   including direct route work and nonempty Artifact follow history.
4. Reconcile durable provider, terminal, automation, webhook, AgentEvents
   and Code Mode work using verified process and claim identity. Preserve
   existing session state and never replay ambiguous work. AgentHost now
   retains one bounded blocker for ambiguous original automation history,
   claim cancellation/error, failed webhook callbacks, and missing or pruned
   terminal writes instead of treating local restart recovery as proof.
   Its existing scheduler, retries and UI state remain unchanged. The actual
   current-generation provider/terminal cleanup now observes local scoped
   process and child-exit evidence and retains unknown outcomes. This does
   not identify prior-generation processes or prove provider-side completion.
   Code Mode retains the executing leader's admission through terminal
   journal/receipt work and detached local persistence; missing/failed/
   interrupted receipt writes withdraw proof. A genuinely unused Code Mode
   source now qualifies only from a known baseline and an actual never-used
   runner owner, with withdrawal before real execution and an explicit
   shutdown receipt. Process-scoped promoted-task status and remote
   outcomes remain unqualified. AgentEvents
   schema v6 now records exact claim identity before dispatch, distinguishes
   never offered from matching acknowledged delivery, and atomically retains
   unknown outcomes across retries, lease expiry and pruning. The attached
   local store observer retains actual SQLite work and withdraws source proof
   on prior unknown receipts, failed writes or committed sticky uncertainty
   before releasing its lease. Local MCP bridges now hold two shared
   installation-scoped locks for their entire inbox lifetime, including
   actual database workers. The controller excludes bridge admission before
   prepare through release; offline recovery exclusively owns the separate
   store lock. These do not nest the same lock in the controller and recovery
   child. An active bridge or unverifiable lock owner defers the operation.
   This proof covers participating binaries only: the first maintenance
   update must establish that older bridge processes are stopped. No
   ordinary bridge is forcibly closed, and whole-source proof is not implied.

   The actual poll/push-only AgentEvents source can qualify a known
   generation with a clean receipt baseline and exclusive bridge admission;
   webhook enrollment and verification still lack full ownership. Unused
   AgentHost, terminal, automation and Relay owners can qualify only after
   an exact idle local inventory and owned startup settles. The candidate
   rechecks the authenticated, covered existing account database with
   immutable read-only SQLite; missing files, sidecars, session/usage/device
   artifacts, nonempty relay state or unknown baseline defer that proof.
   Real host initialization, effectful account operations, external provider
   or peer work and uncertain relay operations withdraw the proof. This is
   not a terminal receipt for used provider or terminal work.

   Typed synchronous upstream RPC answers now settle local calls only;
   transport uncertainty, task or input continuations, and abandoned
   operations withdraw proof. Actual ordinary HTTP negotiation retains a
   receipt until canonical pool publication; eager discovery and unsupported
   transport paths withdraw before actual work. Typed resource/prompt
   listings, local detached usage writes, subscription reconciliation and
   local connection closure retain their owner through actual completion;
   timeout, detachment or forced cleanup never becomes a clean receipt.
   Shared HTTP peers now use a private generation-owned transport boundary,
   so internal raw peer clones share the same wire receipt without changing
   the typed manager APIs or the separate transparent stdio bridge.
   Admission precedes SDK send construction (which registers local request
   state before its future is polled). A send arriving during reversible
   drain withdraws certainty and retains ownership so ordinary previously
   admitted work can finish; committed fences refuse new dispatch. Bounded
   metadata ties each known finite request ID to its expected typed answer
   until a matching result or protocol error arrives. Unmatched, incompatible,
   abandoned, task/continuation, callback or uncertain transport work does not
   establish a terminal receipt. These receipts certify local wire answers
   only, not caller-side publication, remote application completion or
   outstanding async work. Dedicated private relay transport acquisition
   (including warm cache handout) now enters the same fence and withdraws
   proof before unqualified continuation handling; it does not claim a
   terminal receipt. Current and retired owners, independent local
   producers and alternate transports still need authoritative settlement;
   until those are established no aggregate upstream mark is made.
   Independent local CLI gateway/snippet/skill managers now register their
   exact owner in a separate bounded, serialized durable receipt journal
   before opening shared stores. A same-installation CLI can still run
   alongside the daemon; its process-global manager retains both existing
   shared admission/store locks through its lifetime, including cancellation.
   The controller's exclusive transition lock excludes active CLI owners;
   every fence, stopped-generation receipt and candidate baseline also
   requires the exact authenticated clean receipt inventory. Process exit or
   command success alone cannot clear unresolved work. A full receipt ledger
   retains sticky uncertainty instead of discarding history or forbidding
   subsequent ordinary fallback. Missing or older history stays unknown.
   Registration failure is explicit before local manager construction; it
   never reroutes/replays an action. macOS/Windows rolling remains unsupported.

   A successful genuinely local-only skill list/search can settle its own
   local CLI receipt: both configured and published upstream inventories
   are empty, all actual local startup and catalog work has completed, and
   the exact sole global manager is retired and dropped. The shared lifetime
   lock is retained until process exit even after that receipt; any second
   manager start invalidates a single-manager terminal claim. Skill get/read
   (detached usage), configured upstreams, Code Mode executions and parked
   inline continuations still need their own actual terminal receipts.
   Direct local snippet store operations that never construct a manager
   also use the same exact process registration before actual dispatch
   (after remote selection, confirmation and dry-run). Successful scoped
   add/get/list/validate/remove can retire their own receipt only after
   the actual local store worker and any checker child/relay have settled.
   The checker receipt uses a bounded child reap and actual relay join;
   an uncertain observation leaves the result unchanged and the receipt
   unresolved. Hosted checker startup withdraws background proof before
   actual subprocess start. Deterministic execution/fixture and other
   unqualified artifact operations remain unresolved with a typed reason;
   ordinary subsequent local operations are still allowed and cannot clear
   an earlier owner's uncertainty. This does not establish complete Code
   Mode or upstream source proof.
   The private gate now verifies exclusive admission on the actual private
   bridge inode (a read lock is refused with WouldBlock), and the ordinary
   maintenance path itself acquires that owner. The local shared inbox is
   bound to its source before listener admission even in poll/push-only mode.
   A fresh-known generation with exact clean local receipts and no configured
   external enrollment route may account that local owner; each private
   readiness/drain observation rechecks durable receipts under actual bridge
   exclusion. Open receipts remain busy until an exact later clean census,
   and unexpected ownerless/open or sticky-unknown history withdraws proof.
   Existing admitted ingress work may finish locally but an unowned store
   operation withdraws source proof before proceeding. Configured webhook
   enrollment/verification and nonparticipating older writers remain
   unqualified; no configuration is changed to manufacture absence.
   Delivery acknowledgment is not proof of remote application work. Old
   pruned v2+ history remains unknown, including empty surviving history;
   no ordinary retry or GC clears it. The isolated two-build recovery
   fixture verifies authenticated v5 backup, actual v6 migration, prior
   image refusal of v6 and restoration/reopen of prior v5 state. This is
   local schema recovery evidence, not signed release qualification. The
   first capable release requires ordinary verified maintenance transition.
5. Complete upstream lifecycle ownership for discovery, recovery,
   notifications and replacement pools. A locally ended permit cannot prove
   an unfinished remote MCP call or task ended; resolve its terminal
   disposition or keep it unknown.
   Actual admitted Stash transfers now retain their owner through blocking
   file I/O and durable settlement/compensation; send buffers and recovery
   census remain distinct. Promoted Code Mode task receipt ownership remains
   until exact authorized terminal observation plus local operation
   completion witness; unobserved/canceled/failed/TTL or pending delivery is
   unknown. Actual pooled synchronous typed RPC responses (including exact
   catalog-bound calls) settle only the local call; transport uncertainty,
   dropped polls or asynchronous continuation withdraw proof. None imply
   remote application completion.
6. Extend actual fenced local initialization beyond the current covered
   standalone lazy topology, including all configured provider/storage
   conditions; prove exact durable migrations and any owned effects before
   release. Keep remote health separate from lazy manager readiness.
7. Exercise an actual two-image supervised handoff with the configured
   installation, including verified pre-admission restoration and unknown
   release refusal, before advertising complete support.

A supported candidate needs an initialization boundary separating durable
local setup from effects that can escape the process: provider recovery,
webhook/event and automation claims, relay, external upstream discovery and
detached storage/skill/config tasks. Each owner must defer its active workers
until admission opens, or demonstrate that candidate-time initialization is
local, bounded and included in the verified recovery contract. Persisted
pending work must reconcile without re-dispatch during quarantine. The
readiness probe above cannot substitute for those proofs.

The current offline export verifies the canonical installation and configured
external stores covered by its manifest; it intentionally excludes some
operator-managed data, caches and workspaces. Before first activation, a
synthetic supervised fixture must demonstrate exact prior image/manifest
verification, candidate migration while fenced, pre-admission restoration
under exclusive ownership, readiness of the restored generation and refusal
after ambiguous release. Uncovered or unverified durable destinations remain
unsupported, not best-effort rollback.

## Required handoff evidence

The following are implementation gates, not optional best-effort checks.

1. **Reversible admission.** One update transaction must fence new requests,
   agent turns, terminal starts, webhooks, automation dispatch, background and
   detached Code Mode, file writes and reconnect paths across all owning
   runtimes. Existing admitted work must be allowed to finish. Unknown
   ownership or state, a busy deadline, or an interrupted observation reopens
   admission and defers. Do not infer zero from a missing process or a
   truncated session list.
2. **Single-master compatibility.** The installation lifecycle lock remains
   the authority before durable state opens. The running binary and candidate
   must agree on a verified update protocol and durable-state compatibility,
   including rollback across any schema migration. Different `LABBY_HOME`
   roots may use the same executable pathname: an installation-local lock
   alone cannot prove it is safe to replace that shared binary.
3. **Durable recovery.** Once old work is fenced and settled, obtain the
   supported offline, authenticated durable-state bundle and verify it under
   the same installation and browser ownership boundaries. Persist the old
   binary receipt and transaction journal before activating. The bundle's
   documented coverage exclusions must be respected; insufficient coverage
   defers the update.
4. **Candidate readiness in quarantine.** Initialize the candidate without
   admitting normal requests or starting unfenced background work. Verify its
   actual application readiness, exact running image and supervisor ownership;
   an old endpoint response, a binary version probe, or the pre-initialization
   quarantine socket is not sufficient. The listener may preserve queued
   accepts where the existing supervisor supports it, but existing TCP and
   WebSocket connections are not promised to survive process exit.
5. **Commit or rollback.** The coordinator needs a durable commit boundary
   before releasing candidate admission. If startup fails before new work is
   admitted, stop the quarantined candidate and restore the verified old
   binary and compatible state under exclusive ownership. If admission might
   already have reopened, never automatically restore a snapshot over
   possible new writes. Recovery must distinguish this uncertainty and require
   explicit operator action. Existing sessions reconnect using their durable,
   stable identities; never replay an in-flight mutation to another master.

## Tests

Deterministic sidecar fixtures exercise separate release staging and receipt
integrity, exact local control generation, bounded preparation and cancellation,
request/upgrade lease lifetime using a loopback listener, unsupported full-host
evidence, quarantine before startup, and exclusion of control paths from
offline recovery. The native installer tests use mocked launchd tools. These
tests do not contact a live provider, restart a real service, or demonstrate
zero-downtime migration.

Until all handoff gates are implemented and independently tested in a supported
topology, activation remains explicit planned maintenance. Do not treat a
successful preparation result as an installed update.
