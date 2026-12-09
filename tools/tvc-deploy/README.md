# tvc-deploy

Standalone deploy + Turnkey org-management helper for `parser_app`. See `src/main.rs`
for the full subcommand list (`--help` prints it too).

Requires the `tvc` CLI at the version CI pins (0.20.0). CI uses Turnkey's static
release binary, checked against a pinned SHA-256 (see `.github/workflows/tvc-deploy.yml`);
`cargo install tvc --locked --version =0.20.0` also works but needs `libpcsclite-dev` on Linux.

## Auditing an org: members and pending operations

To see who is in an org and what is waiting for approval, run these from this directory.
`<alias>` is the org's name under `[orgs.*]` in `~/.config/turnkey/tvc.config.toml`
(quote it if it contains spaces), or the org's UUID:

```
cargo build --release
B=./target/release/tvc-deploy

# Every user: id, display name, email
$B list-users --org <alias>

# Activities not yet finished, newest first
$B list-activities --org <alias> \
  --status consensus_needed,pending,created,authenticators_needed

# Every invitation with its status (created/accepted/revoked)
$B list-invitations --org <alias>
```

`CREATED_AT` in the activity table is a Unix timestamp. Use `date -u -d @<ts>` to
convert it.

Before you approve anything:

- **Look for duplicates.** The same intent submitted twice (for example, two
  `CREATE_INVITATIONS` for one person a few seconds apart, or two
  `DELETE_INVITATION` for the same invitation id) shows up as two rows. Approve
  one and reject the other.
- **Read the summary before approving.** Each summary is decoded from the
  activity's intent, with user and tag ids replaced by display names. For example:
  `sets root quorum to 2 of 3: <names>`, `deletes users: <name>`,
  `updates user <name> (email -> ...)`. Types without a dedicated summary
  show `ACTIVITY_TYPE_* (field=value; ...)`: the intent's top-level fields,
  with secret-like fields (OTP codes, tokens, encrypted bundles) shown as
  `<redacted>`, long values cut to 40 characters, and nested objects and lists
  shown only by size (`{N field(s)}`, `[N item(s)]`). Use
  `$B view-activity --activity-id <id> --org <alias>` for one activity's votes
  so far, and `$B list-activities --json ...` for the full raw intent.

### Upgrading `turnkey_client`

Activity summaries are guarded so a client upgrade can't silently change what
approvers see:

- `decode_intent` has no catch-all arm. A new intent type fails to compile with
  "non-exhaustive patterns". Give it a dedicated arm in `src/invite.rs`
  (always do this for a new version of an intent that already has one, e.g.
  `CreatePolicyIntentV4`), or add it to `src/invite/generic_intents.rs` to use
  the generic `field=value` summary. A removed type fails to compile until it's
  dropped from that list. A type with both a dedicated arm and a list entry is
  an unreachable pattern, which clippy rejects.
- `testdata/generic_intent_fields.txt` lists every field the generic summary
  can print, and whether it's `shown` or `redacted`. If an upgrade adds a
  field, `generic_intent_field_snapshot` fails and lists the new lines. Check
  that each new `shown` field is safe to print, and add a
  `GENERIC_REDACTED_FIELDS` entry in `src/invite.rs` if it isn't. Then run:

  ```
  UPDATE_INTENT_SNAPSHOT=1 cargo test generic_intent_field_snapshot
  ```

  and commit the updated file with the upgrade.

## Inviting a batch of users

To invite a whole team in one activity (and therefore one consensus approval, if
the org requires it):

1. **Authenticate.** Either run `tvc login` once (writes
   `~/.config/turnkey/tvc.config.toml`), or set
   `TVC_ORG_ID` / `TVC_API_KEY_PUBLIC` / `TVC_API_KEY_PRIVATE` (all three, or
   none) in the environment. `invite` picks whichever is available; use
   `--org <alias>` to pick a specific org from the config file instead of the
   active one.

2. **(Optional) Look up user-tag ids**, if you want to assign tags on invite.
   Tags are referenced by **UUID, not name**:

   ```
   tvc-deploy list-tags --org <alias>
   ```

   `tvc-deploy list-invitations --org <alias>` shows every invitation in the
   org with its status (created/accepted/revoked) -- useful for checking
   whether someone's accepted yet, since Turnkey doesn't email you that.

   `tvc-deploy list-activities --org <alias>` lists activities newest-first,
   with `--status`/`--activity-type` filters and `--limit`. Its default
   (non-`--json`) output is a table (id/type/status/created_at/summary) that
   wraps to your terminal width, and decodes each activity's `intent` into a
   short summary -- e.g. `updates tag 'releaser' (adds <user's display
   name>)` instead of just `ACTIVITY_TYPE_UPDATE_USER_TAG` -- resolving
   tag/user ids to their display names, so you don't have to cross-reference
   `list-tags`/`list-users` by hand. Add `--json` to dump the full raw activity (intent, votes,
   fingerprint) instead -- handy for comparing two activities that look like
   duplicates, since the dashboard doesn't make that easy either. A
   duplicate is usually the same intent submitted twice (e.g. a deploy
   retried before the first one finished consensus) -- the fingerprints will
   differ because they include the submission timestamp, but the `intent`
   payloads will be identical.

   `tvc-deploy view-activity --activity-id <id> --org <alias>` shows the
   same decoded summary for one activity, plus its full status/fingerprint
   and who's voted so far -- useful for digging into a specific activity
   flagged by `list-activities` without the surrounding noise of a full
   list.

3. **Write an `invitees.json`** listing everyone to invite:

   ```json
   {
     "accessType": "all",
     "invitees": [
       {"userName": "Alice", "email": "alice@co.com", "tags": ["<tag-uuid>"]},
       {"userName": "Bob", "email": "bob@co.com", "accessType": "web"}
     ]
   }
   ```

   - `accessType` is one of `web` | `api` | `all`. The top-level value is the
     default for every invitee; a per-invitee `accessType` overrides it.
   - `tags` is optional per invitee (defaults to none).

4. **Send the batch:**

   ```
   tvc-deploy invite --file invitees.json --org <alias>
   ```

   This resolves your own user id via `whoami` (used as `senderUserId`) unless
   `--sender-user-id <id>` is given, then submits all invitees as a single
   `create_invitations` activity.

   Before sending, it fetches the org's current members *and* pending
   invitations and skips any invitee whose **canonical** email (lowercased,
   `+suffix` stripped) matches either -- so `alice+dev1@co.com` is treated as
   the same person as `alice@co.com`, and inviting the same email twice
   before they accept is caught and skipped too. To bypass this for
   specific invitees (e.g. you deliberately want a `+dev` test account for
   someone who's already a real member), set `"allowExisting": true` on that
   invitee (or at the file's top level, for the whole batch) -- this lives in
   the file you already curated, not as a repeated command-line flag:

   ```json
   {"userName": "Alice", "email": "alice+dev1@co.com", "allowExisting": true}
   ```

   Or disable the check entirely with `--include-existing`.

5. **Approve, if needed.** If the org's policies require consensus, the command
   prints the activity id and the exact follow-up command instead of erroring:

   ```
   tvc-deploy approve-activity --activity-id <id> --org <alias>
   ```

   Approval must come from a quorum member — run it authenticated as that
   person (their own `tvc login` / env vars), not necessarily the same
   credentials that sent the invite.

A single invite (no file) works the same way with flags instead of a file:

```
tvc-deploy invite --user-name Alice --email alice@co.com --tags <tag-uuid> --org <alias>
```

## Batch-creating policies from a template

See `templates/releaser-initiator-policies.json` for an example: a template
with `{{PLACEHOLDER}}` tokens for tag ids that differ per environment, rendered
via a `--vars` file before submission. `--dry-run` renders and prints
without submitting, useful for checking a template against a new org's tags
before it actually creates anything:

```
tvc-deploy list-tags --org prod                                  # look up prod tag ids
tvc-deploy create-policies --file templates/releaser-initiator-policies.json \
  --vars prod-vars.json --dry-run --org prod                     # verify rendering
tvc-deploy create-policies --file templates/releaser-initiator-policies.json \
  --vars prod-vars.json --org prod                                # actually create
```

### Basic / read-only access

`accessType` on an invite only controls *how* a user authenticates (web
dashboard vs. API key) -- it is not a permission level, and there is no
built-in "basic" tier. Permission scoping is entirely policy-driven, so a
read-only user is one who's been tagged and given an explicit deny.

`templates/readonly-policy.json` is a single-policy template for exactly
that: `EFFECT_DENY` on every activity type (`condition: "true"`), scoped via
`consensus` to only apply to whoever holds the given tag. Because
`EFFECT_DENY` always wins over any conflicting `EFFECT_ALLOW`, this acts as a
hard guardrail even if the tagged user later picks up other allow policies.
Queries (`list_*`/`get_*`) aren't gated by policies at all, so a read-only
user can still browse the org, wallets, policies, etc. -- this only blocks
activities that change state:

```
tvc-deploy create-policies --file templates/readonly-policy.json \
  --vars readonly-vars.json --org <alias>
```

### Checking a user's permissions before they need them

Turnkey has no dry run, so a missing policy only shows up as a rejected
activity. `check-permissions` evaluates the org's root quorum and policies
offline for each TVC app lifecycle step (create app, create deployment,
approve manifest, set live, delete/restore deployment, delete app), as if the
user approved alone:

```
tvc-deploy check-permissions --org <alias> --user <id|email|display name>
```

Each step prints `OK` with the root quorum or the allowing policy, `DENIED`
with the deny policy, `MISSING`, or `UNKNOWN` when a policy uses an expression
the checker can't read (it never guesses). It exits non-zero if a required
step isn't `OK`. `create operator` is optional: `tvc app create` registers new
operators inside the app activity. A root quorum of one bypasses policies, so
an org where someone is root says little about whether the policies are right.

## Deploying

### Choosing the ABI trust posture

Every `deploy` and `initiate` must pick exactly one of (there is no default; the
posture is chosen per deployment, and prod runs `--accept-unsigned-abis` today):

```
--accept-unsigned-abis                      # accept caller ABI mappings with no signature
--accept-signatures-from-pubkey <HEX_PUBKEY>  # only accept mappings signed by this key (repeatable)
```

The chosen flag is appended to the deployment's `pivotArgs`, so it is part of the
manifest the operators approve. That is the whole point: a signer verifying a
deployment reads the posture straight off the manifest, instead of trusting a
per-request signal or parser logs (Turnkey does not surface those today).

`--accept-signatures-from-pubkey` rejects unsigned mappings outright, plus anything
signed by a key that was not passed. `--accept-unsigned-abis` accepts unsigned
mappings; a signature that IS present still has to verify, but its signer is not
checked, since an attacker facing an identity check would just drop the signature.

Switching posture means a new deployment: the flags live in the manifest, so there
is no way to flip a running deployment (and no way to flip it per request).

`tvc-deploy deploy` refuses to run if the target `--app-id` already has a
`create_tvc_deployment` activity awaiting consensus, since Turnkey has no
dedup for this -- submitting the same deploy twice (e.g. a retry before the
first finished consensus) creates a second, independent activity rather than
reusing the pending one:

```
error: app <app-id> already has 1 deployment activity(ies) awaiting consensus: <activity-id>
approve or reject the existing one first (tvc-deploy approve-activity / reject-activity --activity-id <id>), or pass --force to submit anyway
```

Resolve the existing activity (approve or reject it) and re-run, or pass
`--force` to submit anyway. The check uses the active org by default; pass
`--org <alias>` on `deploy` if the deployment's org differs from it.

### Manifest check before approving

`deploy`, `deploy-pivot` and `approve` approve with `--dangerous-skip-interactive`,
which turns off tvc's own manifest review. Before signing, the helper reads the
deployment back (`GetTvcDeployment`) and refuses unless its QOS manifest's
`pivot.hash` equals `--expected-digest` (the digest the gate just verified),
`pivot.debugMode` matches the requested mode, and the deployment was created
from `--image-url`. A missing or unparseable field also refuses. The approval is
then made over those exact manifest bytes (`tvc deploy approve --manifest ...
--manifest-id ...`), not a second fetch. `approve` takes `--org` like the other
API commands. It also prints the ABI trust posture read from the manifest's pivot
args (accept-unsigned, or the signer keys), so the approver sees which posture
they are signing; the posture itself is not enforced at approve.

### Verifying the digest on its own

`deploy` runs the digest gate itself, so a normal deploy needs nothing extra.
`verify-digest` exposes the same gate as a standalone command:

```
tvc-deploy verify-digest \
  --image-url "$IMAGE_URL" --expected-digest "$PIVOT_DIGEST"
```

Useful when the expected digest has to be recorded somewhere else before the
deployment is created. `deploy` verifies the digest, but only once it is already
running, which is too late to stop a wrong digest from being committed
elsewhere first. Run this, record the digest, then deploy.

No Turnkey auth needed, just Docker: it creates a container from the image,
extracts `/parser_app`, sha256s it, and exits non-zero on a mismatch.

### Deploying any other pivot

`deploy` is specific to `/parser_app` (gRPC health, `--host-ip`/`--host-port`).
`deploy-pivot` runs the same digest gate / create / approve / poll-healthy /
set-live flow for any pivot binary, with the pivot's path and health check given
as flags and its arguments passed verbatim after a literal `--`:

```
tvc-deploy deploy-pivot \
  --app-id <app-id> \
  --image-url "ghcr.io/anchorageoss/parser_http_server:<tag>@sha256:<image-digest>" \
  --pivot-path /parser_http_server \
  --expected-digest <sha256 of /parser_http_server> \
  --health-check http \
  --operator-id <operator-id> \
  -- --accept-unsigned-abis --boot-proof-source nsm
```

To deploy an image built from a fork (`ghcr.io/<owner>/...`) against your own
Turnkey org, and to verify someone else's image by rebuilding it, see
[Deploying from a fork](../../docs/wallet-integration/self-hosted-tee/getting-started.mdx#deploying-from-a-fork).

- Everything after `--` becomes the manifest's `pivotArgs`, in order. A pivot
  flag that collides with one of `deploy-pivot`'s own (e.g. `--port`) goes to the
  pivot when it is after `--`. Without the separator it is rejected as an unknown
  argument.
- `--health-check` is `http` or `grpc`. It must match what the pivot serves:
  `parser_http_server` is HTTP, while a bare `parser_app` is gRPC only and stalls
  at `0/N` healthy under an HTTP probe. `--port` (default 3000) is both the
  health-check port and the public ingress port.
- `--qos-version` defaults to `0.12.1`. `--dangerous-debug-mode` deploys with
  zeroed PCRs and readable enclave logs. The app must allow debug deployments,
  and an attesting pivot such as `parser_http_server --boot-proof-source nsm`
  never goes healthy in debug mode, because its doc can't bind to the manifest's
  PCRs.
- The operator approving the deployment must be in the app's manifest set, and
  you must hold its key. `--operator-seed` (or `TVC_CI_OPERATOR_SEED`), or else
  the logged-in org operator key, signs the approval. Approval fails with "not
  part of manifest set" otherwise. With a seed, tvc finds the operator by its
  public key, so `--operator-id` is only passed to tvc when there's no seed.
- The pending-activity check and `--force` behave as for `deploy`.

## Pruning deployments

Deployments accumulate: every `deploy` creates a new one, and old ones are not
cleaned up automatically. Two subcommands remove them. The delete itself goes
straight to the Turnkey API (a delete carries no manifest, so unlike `deploy` it
doesn't shell out to `tvc` to submit it); `prune` additionally shells out to
`tvc app status` to enumerate an app's deployments before deleting. Each surfaces
the activity id + the `approve-activity` follow-up when the org needs consensus,
exactly like invite/policy.

`delete-deployment` is the primitive, one deployment by id:

```
tvc-deploy delete-deployment --deploy-id <id> --org <alias>
```

`prune` is the convenience wrapper: keep the live deployment plus the `--keep`
newest (default 2), delete the rest.

```
# eyeball the plan first, nothing is deleted
tvc-deploy prune --app-id <app-id> --keep 2 --org <alias> --dry-run

# then for real (prompts before deleting; --yes bypasses for automation)
tvc-deploy prune --app-id <app-id> --keep 2 --org <alias>
```

`prune` lists deployments from `tvc app status`, orders them by the `created_at`
of their `create_tvc_deployment` activity (newest first), and prints a
`KEEP`/`DELETE` plan before doing anything:

```
prune plan for app <app-id> (keep newest 2 + live):
  KEEP   deploy-d  created_at=1737000400 (live)
  KEEP   deploy-c  created_at=1737000300
  DELETE deploy-b  created_at=1737000200
  DELETE deploy-a  created_at=1737000100
```

Guards:

- The live deployment (the `Targeted Deployment:` in `tvc app status`) is never
  deleted. Turnkey also refuses this server-side; to remove the live one, set a
  different deployment live first, or delete the whole app.
- `--keep` must be `>= 1`.
- A deployment with no matching `create_tvc_deployment` activity (so it can't be
  dated) is protected and flagged, not deleted.
- `prune` enumerates deployments by shelling out to `tvc app status`, which has
  no `--org` flag of its own: it always uses env-var auth (if
  `TVC_ORG_ID`/`TVC_API_KEY_PUBLIC`/`TVC_API_KEY_PRIVATE` are all set) or
  otherwise the config file's active org. So `--org` is rejected outright under
  env-var auth (it would be silently ignored by `tvc app status` otherwise),
  and under config auth `--org` must resolve to the same org as the config's
  active org, or `prune` fails fast rather than enumerate one org and delete
  against another.

Consensus works the same as everywhere else: `prune`/`delete-deployment` only
surface the activity id, and a quorum member runs `tvc-deploy approve-activity
--activity-id <id> --org <alias>` authenticated as themselves.
