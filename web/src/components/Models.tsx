import { useEffect, useState } from "react";
import {
  ApiError,
  deleteAdapterEnv,
  listAdapterEnv,
  setAdapterEnv,
  type AdapterEnvView,
} from "../api";
import { ErrorBox, Loading } from "./util";

const KEY_PRESETS: Record<string, string[]> = {
  "*": ["MODEL", "OPENAI_BASE_URL", "ANTHROPIC_BASE_URL"],
  opencode: [
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_BASE_URL",
    "ANTHROPIC_BASE_URL",
    "OPENROUTER_API_KEY",
  ],
  claude: [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_MODEL",
  ],
  codex: ["OPENAI_API_KEY", "OPENAI_BASE_URL", "OPENAI_MODEL"],
  aider: [
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "DEEPSEEK_API_KEY",
    "AIDER_MODEL",
  ],
  pi: ["OPENAI_API_KEY", "OPENAI_BASE_URL"],
};

/** Admin panel for CP-managed model credentials and endpoints.
 *
 * Secrets are sealed to node public keys (ADR 0028/0029): the list endpoint
 * only returns a fingerprint, so re-entering a value is the only way to
 * rotate it. Model *selection* for a run lives in the Assemble form. */
export default function Models({ onError }: { onError?: (e: unknown) => void }) {
  const [items, setItems] = useState<AdapterEnvView[] | null>(null);
  const [adapter, setAdapter] = useState("opencode");
  const [key, setKey] = useState("OPENAI_API_KEY");
  const [value, setValue] = useState("");
  const [nodeId, setNodeId] = useState("");
  const [error, setError] = useState<Error | null>(null);
  const [busy, setBusy] = useState(false);

  const load = () => {
    listAdapterEnv()
      .then(setItems)
      .catch((e) => {
        setError(e instanceof Error ? e : new Error(String(e)));
        if (e instanceof ApiError && e.status === 401) onError?.(e);
      });
  };
  useEffect(load, []);

  const presets = KEY_PRESETS[adapter.trim().toLowerCase()] ?? KEY_PRESETS["*"];
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    if (!adapter.trim() || !key.trim() || !value.trim()) {
      setError(new Error("adapter, key and value are required"));
      return;
    }
    setBusy(true);
    try {
      await setAdapterEnv({
        adapter: adapter.trim(),
        key: key.trim(),
        value: value.trim(),
        node_id: nodeId.trim() || null,
      });
      setValue("");
      load();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (id: number) => {
    setError(null);
    try {
      await deleteAdapterEnv(id);
      load();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    }
  };

  return (
    <section className="panel">
      <h2>Model providers</h2>
      <p className="muted">
        Endpoints and credentials are stored sealed per node. The list shows
        only a fingerprint — values can be rotated but never read back. Pick a
        model name in the Assemble form; these entries tell the adapter which
        provider/key to use.
      </p>
      {error && <ErrorBox err={error} />}
      <form className="form" onSubmit={submit}>
        <label>
          Adapter (id or *)
          <input value={adapter} onChange={(e) => setAdapter(e.target.value)} placeholder="opencode" />
        </label>
        <label>
          Env key
          <input
            list="model-key-presets"
            value={key}
            onChange={(e) => setKey(e.target.value)}
            placeholder="OPENAI_API_KEY"
          />
          <datalist id="model-key-presets">
            {presets.map((k) => <option key={k} value={k} />)}
          </datalist>
        </label>
        <label>
          Value (write-only)
          <input type="password" value={value} onChange={(e) => setValue(e.target.value)} />
        </label>
        <label>
          Node id (empty = all nodes)
          <input value={nodeId} onChange={(e) => setNodeId(e.target.value)} placeholder="global" />
        </label>
        <button type="submit" disabled={busy}>{busy ? "Saving…" : "Save key"}</button>
      </form>

      <h3>Stored entries</h3>
      {items === null ? (
        <Loading>Loading…</Loading>
      ) : items.length === 0 ? (
        <p className="muted">No entries yet.</p>
      ) : (
        <table className="grid">
          <thead>
            <tr>
              <th>Adapter</th><th>Key</th><th>Node</th><th>Fingerprint</th>
              <th>Bytes</th><th>Sealed for</th><th>Pending</th><th />
            </tr>
          </thead>
          <tbody>
            {items.map((it) => (
              <tr key={it.id}>
                <td>{it.adapter}</td>
                <td>{it.key}</td>
                <td>{it.node_id ?? "global"}</td>
                <td><code>{it.fingerprint}</code></td>
                <td>{it.value_len}</td>
                <td>{it.sealed_for.length}</td>
                <td>{it.pending.length}</td>
                <td><button onClick={() => remove(it.id)}>Delete</button></td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </section>
  );
}
