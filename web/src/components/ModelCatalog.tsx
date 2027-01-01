import { useEffect, useState } from "react";
import {
  ApiError,
  addDiscoveredModel,
  deleteCatalogEntry,
  dismissDiscoveredModel,
  getCatalogCheckStatus,
  getCheckSettings,
  deleteModelFallbacks,
  listModelCatalog,
  listModelFallbacks,
  listRouteHealth,
  probeModels,
  reactivateCatalogEntry,
  recheckRoute,
  runCatalogCheck,
  saveCatalogEntry,
  setRouteCooldown,
  saveModelFallbacks,
  selectCatalogModels,
  updateCheckSettings,
  type CatalogCheckStatus,
  type CheckSettings,
  type CatalogEntryInput,
  type CatalogEntryView,
  type CatalogSelection,
  type RouteHealthView,
} from "../api";
import { ErrorBox, Loading } from "./util";

const EMPTY_FORM: CatalogEntryInput = {
  tier: "free",
  provider: "openai",
  base_url: "",
  token: "",
  model: "",
  label: "",
  enabled: true,
};

const ROLES: { key: keyof CatalogSelection; label: string; hint: string }[] = [
  {
    key: "front_id",
    label: "Input / front model (Telegram chat)",
    hint: "cheap intake + watchdog + default for new Telegram chats",
  },
  { key: "brain_id", label: "Brain / planner", hint: "planning + verifier" },
  { key: "worker_id", label: "Workers on nodes", hint: "default for new tasks" },
];

/** Operator catalog of free and paid model endpoints.
 *
 * Every entry carries provider, base URL, a write-only token and a model id.
 * Any entry can be selected for the front, brain or worker role; explicit
 * per-run choices still win over these defaults. */
export default function ModelCatalog({ onError }: { onError?: (e: unknown) => void }) {
  const [items, setItems] = useState<CatalogEntryView[] | null>(null);
  const [selection, setSelection] = useState<CatalogSelection>({
    front_id: null,
    brain_id: null,
    worker_id: null,
  });
  const [check, setCheck] = useState<CatalogCheckStatus | null>(null);
  const [showAll, setShowAll] = useState(false);
  const [settings, setSettings] = useState<CheckSettings | null>(null);
  const [form, setForm] = useState<CatalogEntryInput>(EMPTY_FORM);
  const [editing, setEditing] = useState<number | undefined>(undefined);
  const [error, setError] = useState<Error | null>(null);
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  const [fallbackRoles, setFallbackRoles] = useState<Record<string, number[]>>({});
  const [fallbackRole, setFallbackRole] = useState("worker");
  const [fallbackIds, setFallbackIds] = useState("");
  const [routes, setRoutes] = useState<RouteHealthView[]>([]);

  const load = () => {
    listModelCatalog()
      .then((d) => {
        setItems(d.items);
        setSelection({
          front_id: d.selection.front_id ?? null,
          brain_id: d.selection.brain_id ?? null,
          worker_id: d.selection.worker_id ?? null,
        });
      })
      .catch((e) => {
        setError(e instanceof Error ? e : new Error(String(e)));
        if (e instanceof ApiError && e.status === 401) onError?.(e);
      });
  };
  const loadFallbacks = () => {
    listModelFallbacks()
      .then((d) => setFallbackRoles(d.roles ?? {}))
      .catch((e) => setError(e instanceof Error ? e : new Error(String(e))));
  };
  const saveFallbacks = async () => {
    const ids = fallbackIds
      .split(",")
      .map((s) => Number(s.trim()))
      .filter((n) => Number.isInteger(n) && n > 0);
    setError(null);
    setBusy(true);
    try {
      await saveModelFallbacks(fallbackRole.trim().toLowerCase(), ids);
      setNotice(`Fallbacks saved for ${fallbackRole}.`);
      loadFallbacks();
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };
  const removeFallbacks = async () => {
    setBusy(true);
    try {
      await deleteModelFallbacks(fallbackRole.trim().toLowerCase());
      loadFallbacks();
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };
  const loadCheck = () => {
    getCatalogCheckStatus()
      .then(setCheck)
      .catch((e) => setError(e instanceof Error ? e : new Error(String(e))));
  };
  const loadSettings = () => {
    getCheckSettings()
      .then(setSettings)
      .catch((e) => setError(e instanceof Error ? e : new Error(String(e))));
  };
  const loadRoutes = () => {
    listRouteHealth()
      .then((d) => setRoutes(d.routes ?? []))
      .catch((e) => setError(e instanceof Error ? e : new Error(String(e))));
  };
  useEffect(() => {
    load();
    loadCheck();
    loadSettings();
    loadFallbacks();
    loadRoutes();
  }, []);

  const routeAction = async (id: number, action: "recheck" | "cooldown", secs?: number) => {
    setError(null);
    setBusy(true);
    try {
      if (action === "recheck") await recheckRoute(id);
      else await setRouteCooldown(id, secs ?? 900);
      setNotice(action === "recheck" ? "Route unblocked for recheck." : "Cooldown updated.");
      loadRoutes();
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const toggleSetting = (key: Exclude<keyof CheckSettings, "route_retry_limit" | "assembly_step_limit">) =>
    settings && saveSettings({ [key]: !settings[key] });

  const saveSettings = async (patch: Partial<CheckSettings>) => {
    if (!settings) return;
    setError(null);
    setBusy(true);
    try {
      const next = await updateCheckSettings(patch);
      setSettings(next);
      setNotice("Model settings saved.");
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const probeNow = async () => {
    setError(null);
    setNotice("");
    setBusy(true);
    try {
      const s = await probeModels();
      setNotice(`Probed ${s.probed}: ${s.ok} answered, ${s.failed} failed.`);
      load();
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const checkNow = async () => {
    setError(null);
    setNotice("");
    setBusy(true);
    try {
      const s = await runCatalogCheck();
      setNotice(
        `Checked ${s.checked}: ${s.available} available, ${s.retired} retired, ${s.discovered} new, ${s.failed} failed.`,
      );
      load();
      loadCheck();
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const discoveredAction = async (id: number, add: boolean) => {
    setError(null);
    setBusy(true);
    try {
      if (add) {
        await addDiscoveredModel(id);
        setNotice("Model added to the free list.");
        load();
      } else {
        await dismissDiscoveredModel(id);
        setNotice("Discovered model dismissed.");
      }
      loadCheck();
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const reactivate = async (id: number) => {
    setError(null);
    setBusy(true);
    try {
      await reactivateCatalogEntry(id);
      setNotice("Model reactivated.");
      load();
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const reset = () => {
    setForm(EMPTY_FORM);
    setEditing(undefined);
  };

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    setNotice("");
    if (!form.provider.trim() || !form.model.trim()) {
      setError(new Error("provider and model are required"));
      return;
    }
    setBusy(true);
    try {
      await saveCatalogEntry(form, editing);
      setNotice("Saved. The token can never be read back.");
      reset();
      load();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };

  const edit = (entry: CatalogEntryView) => {
    setEditing(entry.id);
    setForm({
      tier: entry.tier,
      provider: entry.provider,
      base_url: entry.base_url,
      token: "",
      model: entry.model,
      label: entry.label,
      enabled: entry.enabled,
    });
    // An empty token input means "keep" — the placeholder shows the tail.
    setNotice(`Editing ${entry.model}; leave token empty to keep the stored one.`);
  };

  const remove = async (id: number) => {
    setError(null);
    setBusy(true);
    try {
      await deleteCatalogEntry(id);
      load();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };

  const saveSelection = async () => {
    setError(null);
    setNotice("");
    setBusy(true);
    try {
      const next = await selectCatalogModels(selection);
      setSelection(next);
      setNotice("Role selection saved.");
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };

  // The catalog is a shortlist of models that actually answered a probe.
  // Operators can still temporarily reveal everything to fix broken entries.
  const visible = showAll
    ? (items ?? [])
    : (items ?? []).filter((e) => e.probe_status === "ok");

  const renderTable = (tier: "paid" | "free") => {
    const rows = visible.filter((e) => e.tier === tier);
    return (
      <>
        <h3>{tier === "paid" ? "Paid" : "Free"}</h3>
        {rows.length === 0 ? (
          <p className="muted">No {tier} entries yet.</p>
        ) : (
          <table className="grid">
            <thead>
              <tr>
                <th>Provider</th><th>Base URL</th><th>Model</th><th>Label</th>
                <th>Token</th><th>Status</th><th>Probe</th><th>Fails</th><th />
              </tr>
            </thead>
            <tbody>
              {rows.map((entry) => (
                <tr key={entry.id}>
                  <td>{entry.provider}</td>
                  <td><code>{entry.base_url || "default"}</code></td>
                  <td>{entry.model}</td>
                  <td>{entry.label}</td>
                  <td>{entry.token_set ? `ends in ${entry.token_tail}` : "none"}</td>
                  <td>{entry.enabled ? "enabled" : "disabled"}</td>
                  <td>
                    {entry.probe_status === "ok"
                      ? `ok ${entry.probe_latency_ms ?? 0} ms`
                      : entry.probe_status === "error"
                        ? `error (${(entry.probe_error ?? "unknown").slice(0, 40)})`
                        : "untested"}
                  </td>
                  <td>{entry.probe_failures}/3</td>
                  <td>
                    <button onClick={() => edit(entry)}>Edit</button>{" "}
                    <button className="danger" onClick={() => remove(entry.id)}>Delete</button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </>
    );
  };

  return (
    <section className="panel">
      <h2>Model catalog</h2>
      <p className="muted">
        Two lists — paid and free — of provider endpoints. Each entry stores the
        provider, base URL, write-only token and model id. Pick any entry below
        as the input/front model, the brain, or the default model for workers on
        nodes. Explicit per-run model settings still take precedence.
      </p>
      <label className="check">
        <input
          type="checkbox"
          checked={showAll}
          onChange={(e) => setShowAll(e.target.checked)}
        />
        Show all entries (including unprobed or failed)
      </label>
      {error && <ErrorBox err={error} />}
      {notice && <p className="muted">{notice}</p>}

      <h3>Use for</h3>
      {items === null ? (
        <Loading>Loading…</Loading>
      ) : (
        <div className="form">
          {ROLES.map((role) => (
            <label key={role.key}>
              {role.label} <span className="muted">({role.hint})</span>
              <select
                value={selection[role.key] ?? ""}
                onChange={(e) =>
                  setSelection({
                    ...selection,
                    [role.key]: e.target.value ? Number(e.target.value) : null,
                  })
                }
              >
                <option value="">— no catalog default —</option>
                {!showAll &&
                  (items ?? [])
                    .filter((e) =>
                      Object.values(selection).some((id) => id === e.id),
                    )
                    .filter((e) => !visible.some((v) => v.id === e.id))
                    .map((entry) => (
                      <option key={`selected-${entry.id}`} value={entry.id}>
                        {entry.tier}: {entry.provider} / {entry.model} (selected, not probe-verified)
                      </option>
                    ))}
                {visible
                  .filter((entry) => entry.enabled)
                  .map((entry) => (
                    <option key={entry.id} value={entry.id}>
                      {entry.tier}: {entry.provider} / {entry.model}
                      {entry.label ? ` (${entry.label})` : ""}
                    </option>
                  ))}
              </select>
            </label>
          ))}
          <button type="button" disabled={busy} onClick={saveSelection}>
            Save selection
          </button>
        </div>
      )}

      <h3>Fallback models by role</h3>
      <p className="muted">
        Ordered list of model ids to try when an agent fails with retry budget
        left. Applies to every agent of that role: <code>front</code> (chat),{" "}
        <code>brain</code> (planner/verifier), <code>worker</code> (nodes), or a
        specialized role name such as <code>programmer</code>.
      </p>
      {Object.keys(fallbackRoles).length > 0 && (
        <ul>
          {Object.entries(fallbackRoles).map(([role, ids]) => (
            <li key={role}>
              <code>{role}</code>: {ids.join(" → ") || "(empty)"}
            </li>
          ))}
        </ul>
      )}
      <div className="form-grid">
        <label>
          Role
          <input
            value={fallbackRole}
            placeholder="worker"
            onChange={(e) => {
              setFallbackRole(e.target.value);
              setFallbackIds((fallbackRoles[e.target.value.trim().toLowerCase()] ?? []).join(", "));
            }}
          />
        </label>
        <label>
          Model ids in order (comma separated)
          <input
            value={fallbackIds}
            placeholder="23, 12"
            onChange={(e) => setFallbackIds(e.target.value)}
          />
        </label>
        <button type="button" disabled={busy} onClick={saveFallbacks}>
          Save fallbacks
        </button>
        <button type="button" disabled={busy} onClick={removeFallbacks}>
          Clear role
        </button>
      </div>

      <h3>Availability check</h3>
      <p className="muted">
        Daily by default ({`AGENTGRID_MODEL_CHECK_INTERVAL_SECS`}, 86400 s).
        A model is retired only when the provider answers successfully but no
        longer lists it; the reason and date are kept below. Network errors do
        not retire anything.
      </p>
      <p className="muted">
        {check?.last_run
          ? `last run ${check.last_run.started_at}: checked ${check.last_run.checked}, ` +
            `${check.last_run.available} available, ${check.last_run.retired} retired, ` +
            `${check.last_run.discovered} new, ${check.last_run.failed} failed` +
            ` · probe ${check.last_run.probed}: ${check.last_run.probe_ok} ok / ${check.last_run.probe_failed} failed`
          : "no check run yet"}
      </p>
      {settings && (
        <div className="form">
          <label className="check">
            <input type="checkbox" checked={settings.check_free}
              onChange={() => toggleSetting("check_free")} />
            Daily check: free models (default on)
          </label>
          <label className="check">
            <input type="checkbox" checked={settings.check_paid}
              onChange={() => toggleSetting("check_paid")} />
            Daily check: paid models (default off)
          </label>
          <label className="check">
            <input type="checkbox" checked={settings.probe_daily}
              onChange={() => toggleSetting("probe_daily")} />
            Send a test completion during the daily check
          </label>
        </div>
      )}
      {settings && (
        <form className="form" onSubmit={(event) => {
          event.preventDefault();
          const form = new FormData(event.currentTarget);
          void saveSettings({
            route_retry_limit: Number(form.get("route_retry_limit")),
            assembly_step_limit: Number(form.get("assembly_step_limit")),
          });
        }}>
          <label>
            Free route retry limit
            <input key={settings.route_retry_limit} type="number" name="route_retry_limit"
              min={0} max={4294967295} step={1} required defaultValue={settings.route_retry_limit} />
          </label>
          <p className="muted">
            0 waits indefinitely (default). One attempt checks the configured free routes
            for a blocked assembly step. Waiting uses no worker slot.
          </p>
          <label>
            Assembly step limit
            <input key={settings.assembly_step_limit} type="number" name="assembly_step_limit"
              min={0} max={4294967295} step={1} required defaultValue={settings.assembly_step_limit} />
          </label>
          <p className="muted">
            0 allows unlimited steps (default). Counts repairs and verification.
            Applies to new auto-approved assemblies without an explicit budget.
          </p>
          <button type="submit" disabled={busy}>Save limits</button>
        </form>
      )}
      <button type="button" disabled={busy} onClick={checkNow}>
        {busy ? "Working…" : "Check now"}
      </button>{" "}
      <button type="button" disabled={busy} onClick={probeNow}>
        Probe inference
      </button>
      <p className="muted">
        Probe sends a tiny chat/completions request and records latency and a
        redacted error per model. It is a real inference call; use deliberately.
      </p>
      {(check?.discovered.length ?? 0) > 0 && (
        <>
          <h4>
            Newly discovered upstream models ({check?.discovered_total ?? 0}
            {(check?.discovered_total ?? 0) > (check?.discovered.length ?? 0)
              ? `, showing ${check?.discovered.length} most recent`
              : ""})
          </h4>
          <table className="grid">
            <thead>
              <tr><th>Provider</th><th>Model</th><th>Base URL</th><th>First seen</th><th /></tr>
            </thead>
            <tbody>
              {check?.discovered.map((d) => (
                <tr key={d.id}>
                  <td>{d.provider}</td>
                  <td>{d.model_id}</td>
                  <td><code>{d.base_url}</code></td>
                  <td>{d.first_seen_at}</td>
                  <td>
                    <button disabled={busy} onClick={() => discoveredAction(d.id, true)}>Add to free</button>{" "}
                    <button disabled={busy} onClick={() => discoveredAction(d.id, false)}>Dismiss</button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </>
      )}

      <h3>Model route health (real agent runs)</h3>
      <p className="muted">
        A successful endpoint probe does not prove the adapter works. This table
        tracks each adapter/provider/model route from real tasks. A failed route
        is temporarily excluded from fallback chains; blocks expire on their own
        and the next task rechecks the route.
      </p>
      {routes.length === 0 ? (
        <p className="muted">No route outcomes recorded yet.</p>
      ) : (
        <table className="grid">
          <thead>
            <tr>
              <th>Adapter</th><th>Provider / model</th><th>Status</th><th>Failures</th>
              <th>Blocked until</th><th>Last error</th><th>History</th><th />
            </tr>
          </thead>
          <tbody>
            {routes.map((r) => {
              const blocked = !!r.blocked_until && Date.parse(r.blocked_until) > Date.now();
              return (
                <tr key={r.id}>
                  <td>{r.adapter}</td>
                  <td><code>{r.provider}/{r.model}</code></td>
                  <td>
                    <span className={`badge ${blocked ? "bad" : r.adapter_probe_status === "ok" ? "ok" : "idle"}`}>
                      {blocked ? "blocked" : r.adapter_probe_status}
                    </span>
                  </td>
                  <td>{r.failures}</td>
                  <td>{blocked ? r.blocked_until : "—"}</td>
                  <td>{r.last_error ?? "—"}</td>
                  <td>
                    {r.errors.length === 0 ? "—" : r.errors.map((e) => (
                      <div key={e.id}><code>{e.kind}</code>: {e.error}</div>
                    ))}
                  </td>
                  <td>
                    <button disabled={busy} onClick={() => routeAction(r.id, "recheck")}>
                      Recheck now
                    </button>{" "}
                    <button disabled={busy} onClick={() => routeAction(r.id, "cooldown", 300)}>
                      Cooldown 5m
                    </button>
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}

      <h3>{editing === undefined ? "Add entry" : "Edit entry"}</h3>
      <form className="form" onSubmit={submit}>
        <label>
          Tier
          <select
            value={form.tier}
            onChange={(e) => setForm({ ...form, tier: e.target.value })}
          >
            <option value="free">free</option>
            <option value="paid">paid</option>
          </select>
        </label>
        <label>
          Provider
          <input
            value={form.provider}
            onChange={(e) => setForm({ ...form, provider: e.target.value })}
            placeholder="openai, anthropic, openrouter, deepseek…"
          />
        </label>
        <label>
          Base URL (address)
          <input
            value={form.base_url ?? ""}
            onChange={(e) => setForm({ ...form, base_url: e.target.value })}
            placeholder="https://api.openai.com/v1"
          />
        </label>
        <label>
          Token (write-only)
          <input
            type="password"
            value={form.token ?? ""}
            onChange={(e) => setForm({ ...form, token: e.target.value })}
            placeholder={editing ? "leave empty to keep" : "provider API key"}
          />
        </label>
        <label>
          Model
          <input
            value={form.model}
            onChange={(e) => setForm({ ...form, model: e.target.value })}
            placeholder="gpt-5, claude-sonnet-4…"
          />
        </label>
        <label>
          Label (optional)
          <input
            value={form.label ?? ""}
            onChange={(e) => setForm({ ...form, label: e.target.value })}
          />
        </label>
        <label className="check">
          <input
            type="checkbox"
            checked={form.enabled ?? true}
            onChange={(e) => setForm({ ...form, enabled: e.target.checked })}
          />
          Enabled
        </label>
        <div>
          <button type="submit" disabled={busy}>
            {busy ? "Saving…" : editing === undefined ? "Add model" : "Save model"}
          </button>{" "}
          {editing !== undefined && (
            <button type="button" onClick={reset}>Cancel</button>
          )}
        </div>
      </form>

      {renderTable("paid")}
      {renderTable("free")}

      {(items ?? []).some((e) => e.status === "retired") && (
        <>
          <h3>Retired (no longer available)</h3>
          <table className="grid">
            <thead>
              <tr><th>Provider</th><th>Model</th><th>Reason</th><th>Date</th><th /></tr>
            </thead>
            <tbody>
              {(items ?? [])
                .filter((e) => e.status === "retired")
                .map((e) => (
                  <tr key={e.id}>
                    <td>{e.provider}</td>
                    <td>{e.model}</td>
                    <td>{e.retired_reason}</td>
                    <td>{e.retired_at}</td>
                    <td>
                      <button disabled={busy} onClick={() => reactivate(e.id)}>Reactivate</button>
                    </td>
                  </tr>
                ))}
            </tbody>
          </table>
        </>
      )}
    </section>
  );
}
