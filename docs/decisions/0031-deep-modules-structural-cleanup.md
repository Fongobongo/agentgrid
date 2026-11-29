# 0031 — Deep modules, narrow interfaces (structural cleanup)

Status: Accepted

`deslop-please` reported 30 structural errors: 9 `module-cycle`, 3 `tangle`,
9 `field-leak`, 2 `shallow-module`, 7 `wide-directory`. All are fixed by
changing layering and interfaces, not by allow-listing. Test suite, clippy,
fmt and the linter are clean.

## Principle

A module should hide a lot behind a small interface. When two modules need
each other, one is at the wrong layer. When callers work on a struct's fields,
the struct has no interface yet.

## 1. `common`: wire vocabulary vs. contract rules

Before: `dto` held both wire types and the rules about them. `nodes.rs` used
`AdapterCapability` from `tasks.rs` while `tasks.rs` used `NodeStatus` and
`NodeEligibility` from `nodes.rs` — a cycle. `dto` showed 10 of 19 helpers.

```mermaid
flowchart LR
  subgraph Before
    tasks["dto::tasks"] <--> nodes["dto::nodes"]
    tasks --> helpers["validators, hashing, protocol versions<br/>(inside dto)"]
  end
  subgraph After
    nodes2["dto::nodes<br/>(AdapterCapability)"] --> contracts["contracts<br/>(rules + constants)"]
    tasks2["dto::tasks"] --> contracts
    tasks2 --> nodes2
    contracts --> types["dto types (data only)"]
  end
```

## 2. CLI: dispatcher façade, shared primitives at the bottom

Before: `commands ↔ tui ↔ workflow` through `list_items`, `api_error`,
`err_if_fail`; `main` called 29 functions from `commands`.

After: `main` calls `commands::dispatch`; handlers are private; the three
shared primitives and credential storage live in `support`, which calls
nothing upward.

```mermaid
flowchart TD
  main --> dispatch["commands::dispatch"]
  dispatch --> handlers["private handlers"]
  dispatch --> tui
  dispatch --> workflow["workflow / nodes / registry"]
  handlers --> support["support: list_items, api_error,<br/>err_if_fail, token I/O"]
  tui --> support
  workflow --> support
```

## 3. `HaRuntime` and `Store`: from field bags to interfaces

Before: every HA submodule reached into `rt.shared`, `rt.config`, `rt.gate`
and `rt.s3`; both `ha` and `store` knew each other's concrete types.

```mermaid
flowchart LR
  subgraph Before
    election -->|rt.shared.*| runtime["HaRuntime (bag of fields)"]
    incremental -->|rt.gate.*| runtime
    snapshot -->|rt.s3| runtime
    runtime -->|Session, Replicator, HaGate| store["Store"]
    store -->|Store methods| ha["ha::artifacts, ha::election"]
  end
```

After: `HaRuntime` exposes operations (`applied_seq`, `observe_epoch`,
`s3_put_snapshot`, `promote_guard`, ...); `store` owns the `WritePolicy`,
`PolicyFactory` and `ChangesetSession` traits and HA implements them. Store
no longer names any HA type; HA never touches a store field.

```mermaid
flowchart TD
  subgraph After2["After — layers point downward"]
    subgraph Orchestration
      routes["routes::router (one façade)"]
      election["ha::election / snapshot / artifacts"]
    end
    subgraph Runtime
      runtime2["HaRuntime<br/>narrow operation methods"]
      policy["ha::write_policy<br/>HaWritePolicy + HaPolicyFactory"]
    end
    subgraph Persistence
      store2["Store<br/>WritePolicy / PolicyFactory / ChangesetSession"]
      changeset["store::changeset (raw SQLite primitives)"]
    end
    routes --> election
    election --> runtime2
    runtime2 --> policy
    policy -. implements .-> store2
    election --> store2
    store2 --> changeset
  end
```

`AppState` no longer starts the WS pump itself: it hands the pump the
registry, store, notifier and a leadership predicate. HA demotion asks
`AppState` to close sockets, so `ha` no longer knows the WS registry.

Interface hardening: `HaRuntime` and `Store` fields are now private. Config
accessors borrow (`node_id() -> &str`, `peers() -> &[HaPeer]`) instead of
cloning on every heartbeat, election and artifact push. `Store::pool()` is the
single raw-SQL seam for ops and tests. `BoxFuture` in `WritePolicy` stays: the
store must hold `Arc<dyn WritePolicy>`, so async trait methods must be
object-safe.

## 4. Node daemon: transport at the bottom, coordination at the top

```mermaid
flowchart TD
  main2["main"] --> coordinator["coordinator (dispatch, drain)"]
  coordinator --> channels["channels (polling, ws)"]
  coordinator --> domain["domain (attempt runner, completion, evals)"]
  channels -->|Dispatcher seam| coordinator
  domain --> io["io (HTTP retry, artifacts, spool)"]
  domain --> platform["platform (git, sandbox)"]
  settings["settings (config, probes, dispatcher)"] --> io
  main2 --> settings
```

Before, `polling → attempt_runner → polling` and `completion/event_sink →
polling` formed a 10-module cycle. The deep `io` layer now owns all retry and
upload behavior; channels only receive work and call a dispatcher seam; the
coordinator owns every cross-domain call. The 40-entry flat `src/` is grouped
into 9 top-level entries.

## 5. Layout

Wide directories were regrouped by concern (`internal/`, `channels/`,
`coordinator/`, `domain/`, `io/`, `platform/`, `settings/`) using `#[path]`
attributes so module paths and `super::` semantics stayed unchanged. Router
assembly moved into `routes::router`; callers see one `Router`, not 132
handlers (fixing `shallow-module`).
