# ADR 0033: Move the control plane from the panel

Status: accepted

## Context

Operators already provision node daemons on real hosts through
`/v1/node-installs`; those hosts are the only machines the control plane has a
verified SSH path to. Moving the control plane itself used to mean editing env
files on three machines and copying SQLite by hand.

## Decision

1. **Opt-in.** `AGENTGRID_MIGRATION_ENABLED=1` is required; the shared admin
   middleware still applies. The feature is off by default because this is a
   remote-shell capability on the control plane.
2. **Host allow-list.** `GET /v1/control-plane/migration/hosts` returns hosts
   from `node_installs` joined to enrolled nodes. `POST` accepts only a host
   from that list — the browser never names an arbitrary address.
3. **Job, not a blocking request.** `cp_migrations` records state, steps and
   the final error. Credentials arrive in the request and are used for the
   SSH work only; they are never written to the table, audit log or step text.
4. **Order.** Verify SSH host key → `VACUUM INTO` snapshot (online backup) →
   tar artifacts → copy current CP binary + DB + archive → install service
   (`compose` or `systemd`) → health-check the new CP → switch each enrolled
   node's `AGENTGRID_SERVER` and restart it → stop the old CP. A failed health
   check stops the job before anything is switched or stopped.
5. **One at a time.** A running job blocks a second one with 409: two CPs
   sharing one SQLite file would be worse than a failed migration.
6. **UI.** `#/cp-migration` selects a provisioned host, install mode, public
   URL, SSH credentials and how to stop the old CP. `#/models` keeps provider
   keys out of run bodies.

## Consequences

- A migration is recoverable up to the health-check step: the old CP is still
  serving and the new one can be inspected. After node switching, a node that
  cannot restart is reported as a WARN and the job ends `failed` so an
  operator notices.
- SSH host-key policy is inherited from `agentgrid-provision`; an unknown key
  is refused unless explicitly pinned or accepted.
- The SQLite copy is taken while the CP serves traffic; no maintenance window
  is needed for the database itself.
- The remote install scripts are fixed templates. Only the validated public
  URL is interpolated; the API is not a general remote-shell endpoint.
- Real SSH execution cannot be exercised in CI; tests cover the job state
  machine, host allow-list, opt-in gate and input validation.
