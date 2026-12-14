-- The alert-only forwarding credential (decision record
-- docs/DECISION_HEADLESS_ATTENTION_FORWARDER.md, option B). A host mints it
-- with its device token so a headless process on the same computer can call
-- POST /v1/attention and nothing else. At most one per host. Only a SHA-256
-- digest of the token is kept. key_generation binds it to the host key it
-- was minted under: rotating the host key invalidates it, and the API also
-- deletes the row on rotation and on revoke. Forward-only.

CREATE TABLE attention_forwarding_credentials (
    host_device_id TEXT PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
    credential_id TEXT NOT NULL UNIQUE,
    token_digest TEXT NOT NULL,
    key_generation INTEGER NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
