# Latch Remote Link control plane

This service owns account/device identity, Mac-approved enrollment, the durable
grant directory, short-lived single-use relay admissions, renewable leases,
and the revocation outbox. It never accepts or forwards Remote Link frames,
gateway credentials, session identifiers, transcript content, paths, terminal
bytes, or device private keys.

The separately deployed relay receives signed room/role/expiry claims only.
Admission claims are short lived and redeemed once. Lease renewals produce a
signed extension that the endpoint forwards over the relay control channel.
Pairing revocation, device revocation, and the account relay switch invalidate
active rooms through the durable outbox and relay-private endpoint.

## Development

```sh
npm install
npm run typecheck
npm test
npm run build
```

PostgreSQL coverage is enabled with an explicitly disposable database:

```sh
TEST_DATABASE_URL=postgres://postgres:password@127.0.0.1:5432/latch_test npm test
```

The test suite drops and recreates the public schema. Never point
`TEST_DATABASE_URL` at a database containing data you need.

## API boundary

Owner bootstrap uses a one-time operator invitation. Device credentials are
returned once and only their digests are stored.

| Route | Caller | Purpose |
| --- | --- | --- |
| `POST /v1/operator/owner-invitations` | operator | Mint one owner invitation. |
| `POST /v1/operator/hosts/:id/revoke` | operator | Revoke one host after offline uninstall; retries are idempotent and do not revoke phones. |
| `POST /v1/accounts/claim` | invitation | Create the owner account. |
| `POST /v1/devices` | account | Register a host or controller identity. |
| `POST /v1/enrollments` | host | Open a bounded enrollment room. |
| `POST /v1/enrollments/:id/claim` | admission code | Register a provisional controller and issue its relay admission. |
| `POST /v1/enrollments/:id/complete` | host | Atomically commit the exact approved controller key and grant. |
| `GET /v1/remote-links` | device | Read current pinned peer key and grant revision. |
| `POST /v1/relay-admissions` | device | Mint a fresh single-use room admission. |
| `POST /private/v1/relay/redemptions` | relay | Redeem once and begin the room lease. |
| `POST /v1/relay-leases/:id/renew` | device | Issue a signed lease-extension claim. |
| `PUT/DELETE /v1/push-registrations` | controller | Register or remove the phone's opaque APNs token. |
| `POST /v1/attention-credentials` | host device token | Mint the host's alert-only forwarding credential (`afc_…`), returned once; replaces any previous one, so calling it again is rotation. Only a digest is stored (`0008_attention_forwarding_credentials.sql`). |
| `DELETE /v1/attention-credentials/current` | host device token | Revoke the host's forwarding credential. Idempotent. |
| `POST /v1/attention` | host device token or forwarding credential | Ask for one attention alert to a paired phone, deduplicated by opaque event id, optionally carrying an opaque `sealed` blob forwarded (never stored) for the phone's notification extension, and an opaque `incidentId` (`inc_…`) used only as the APNs collapse id (never stored or logged). No migration. |

### Forwarding credential

A host mints one alert-only forwarding credential for its headless
attention forwarder (the `latch` CLI's headless owner, which runs while the
Desktop app is closed; decision record
[`docs/DECISION_HEADLESS_ATTENTION_FORWARDER.md`](../../docs/DECISION_HEADLESS_ATTENTION_FORWARDER.md),
option B). It is accepted by `POST /v1/attention` only; every other route
answers it exactly as it answers no credential (401, or the public answer on
the health, account-claim and enrollment-claim routes). A test enumerates
the router so a new route cannot miss this. It spends the host's own
`RATE_LIMIT_PER_MINUTE` budget and `ATTENTION_RATE_PER_HOST` budget, shared
with the host device token. Revoking the host (owner, operator, or the host
itself) or rotating the host key deletes it, and it is also bound to the
host key generation it was minted under. Neither the token nor its id is
logged; the audit log records `attention_credential.mint` and
`attention_credential.revoke` against the host.

Enrollment also uses an independent 256-bit QR-only secret. That secret is
mixed into the Noise prologue by the endpoints and is never sent here.

For operator recovery after host credentials have been removed, see
[`docs/UNINSTALL_CONTRACT.md`](../../docs/UNINSTALL_CONTRACT.md#independent-operator-recovery).
The operator route must first be deployed; it uses the deployment's existing
operator secret and can revoke any host at that deployment.

## Configuration

Copy `.env.example`. Required secrets are:

- `OPERATOR_SECRET`
- `ADMISSION_PRIVATE_KEY_PEM` and `ADMISSION_KEY_ID`
- `RELAY_SERVICE_TOKEN`
- `RELAY_INVALIDATION_SECRET`

Attention notifications are optional and need `APNS_KEY_ID`, `APNS_TEAM_ID`,
and `APNS_PRIVATE_KEY_PEM` together, plus `APNS_TOPIC` (the iOS bundle id) and
`APNS_ENVIRONMENT` (`sandbox` for development-signed builds, `production` for
TestFlight/App Store signing). The visible payload is a fixed sentence; a
host may attach an HPKE blob sealed to the phone, which is forwarded under a
top-level `latch` key with `mutable-content` and never stored or logged. The
service stores only the opaque token and opaque event ids, removes the token when
Apple reports it invalid, and removes it on revoke or unpair. Without APNs
configuration the attention route answers `unconfigured` and nothing else
changes: notifications are best effort and never required for the phone's
own foreground refresh.

`RELAY_URL` must be the public `wss://` endpoint. In production, keep the
control plane and relay at one replica for this release, disable app sleeping
or scale-to-zero, and preserve the `Authorization` header on WebSocket upgrade.
Migrations apply at boot in filename order. `0005_remote_link.sql` and
`0006_push_attention.sql` add the Remote Link and attention state;
`0008_attention_forwarding_credentials.sql` adds the forwarding
credential table (forward-only; it changes no existing row);
`0007_retire_ice_signaling.sql` is the coordinated-cutover migration: it
drops the retired `turn_credentials`, `rendezvous_offers`, `presence`,
`relay_tickets`, and `pairing_requests` tables and revokes every pairing and
phone identity that has no `remote_links` row, so "Pairing required" is the
honest state until the owner re-enrolls. Take a database backup before the
deploy that applies it. Operations are documented in
`docs/REMOTE_LINK_OPERATIONS.md`.
