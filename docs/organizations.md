# Sendwerk: shared transfers and webhooks

## Organizations, teams and retention

Signed-in senders can open **Organizations** from `/my`. Create an organization,
add existing local or SSO accounts by email, and optionally assign them to teams.
An organization may contain multiple independent teams. Organization-level transfers
are shared with organization members; team-level transfers are visible only to
assigned team members and organization administrators.

| Role | Read transfers | Create and manage transfers | Manage members, teams and policy |
| --- | --- | --- | --- |
| Owner | yes | yes | yes, including admins |
| Admin | yes | yes | yes, except owners and other admins |
| Member | yes | yes | no |
| Viewer | yes | no | no |

For teams, both memberships are required and the more restrictive role wins.
Organization owners/admins can access all teams. Removing a member also removes
team assignments and blocks further management requests, including by API key.
Already issued recipient links continue to follow their passwords, grants,
download limits and expiry; membership is not a replacement for recipient
authorization or a way of recovering an end-to-end encryption key.

Select an organization/team upload from its dashboard, or pass
`organization_id` and optional `team_id` in `POST /rest/transfer`. Organization
management endpoints require a signed-in session. Personal transfers, guest
vouchers and incoming file requests remain personal; storage quotas and mail
notifications still belong to the sender. Accounts must already exist before
being added; this version does not send invitations or transfer organization
ownership.

Organization owners/admins configure retention:

- Maximum total file availability, from creation: 1–20 days (default 20).
- Abandoned upload cleanup: 0–8760 hours (default 48; 0 disables early cleanup).
- Transfer metadata, receipt and per-transfer audit retention after expiry:
  0–3650 days (default 30; 0 keeps metadata indefinitely).

Policies are snapshotted at creation, not retroactively applied. Explicit
organization deletion closes the transfer and removes file contents while
retaining its metadata until the configured purge. Instance-wide personal
defaults and separate operator event logs are unchanged. Purges take place
on the regular housekeeping pass, not exactly at the expiry second.
Each organization transfer retains at most 10,000 audit entries, and the
shared audit table remains capped at 200,000 rows. Each organization is limited
to 20,000 retained entries. Organization history occupies at most 180,000 rows,
leaving 20,000 rows for personal transfers. At that organization-wide ceiling,
an ordinary organization event replaces the oldest retained row only inside its
own organization, or is rejected when that organization has no retained row to
replace. The per-transfer limit still evicts the oldest row of the affected
transfer first when that transfer is full. The per-transfer and per-organization
limits reject ordinary audited changes atomically instead of filling the
database without bound. A recipient revocation replaces the oldest row inside
its own organization, or the oldest retained organization row when that
organization has none left, so it remains admissible and records the latest
security decision.
Repeating an unchanged grant limit or revocation does not append another audit
row.

## Reliable webhook delivery

Set `SENDWERK_WEBHOOK_URL` and optionally `SENDWERK_WEBHOOK_SECRET`.
The database commits an outbox event with creation, completion and first
counted download (including ZIP). A worker delivers it; only HTTP 2xx
acknowledges it. Failed requests, timeouts and redirects are retried with
exponential backoff from two seconds up to one hour, at most 12 attempts.
Failed deliveries remain in the dead-letter queue. An instance administrator
can inspect `GET /admin/webhooks` (maximum 100 entries per page) and requeue a failed
event with `POST /admin/webhooks/{event_id}/retry`. The response contains
`deliveries` and `next_cursor`; pass a non-null cursor as `?cursor=...` to
retrieve the next page. A null cursor indicates the end of the queue. Permanently
unwanted failed dead-letter entries can be removed with
`DELETE /admin/webhooks/{event_id}`. The durable outbox is capped at 200,000
entries so an unavailable receiver cannot grow the shared database without
bound. At capacity the oldest failed delivery is discarded first; if every
entry is still pending, the transfer action fails instead of silently losing
its webhook event.

Receivers must deduplicate by the stable JSON `event_id` or
`X-Sendwerk-Event-Id` header: a crash between POST and acknowledgement can
deliver the same event twice. The exact JSON and HMAC-SHA256 signature
(`X-Sendwerk-Signature`) are stable across retries with the same secret.
`sent_at` is the event creation timestamp. Delivery order is not guaranteed.
The URL and secret come from current instance configuration; changing them
also affects pending events. Back up the database including its outbox.
