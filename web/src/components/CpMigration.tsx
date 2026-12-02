import { useEffect, useState } from "react";
import {
  ApiError,
  listMigrationHosts,
  listMigrations,
  startMigration,
  type MigrationHost,
  type MigrationJob,
} from "../api";
import { ErrorBox, Loading } from "./util";

/** Control-plane migration panel.
 *
 * The host list is NOT free-form: the server only accepts hosts that already
 * have a successful node install. Moving the CP copies the live SQLite DB,
 * installs the service on the target, health-checks it, switches the nodes,
 * and then stops the old CP. */
export default function CpMigration({ onError }: { onError?: (e: unknown) => void }) {
  const [hosts, setHosts] = useState<MigrationHost[] | null>(null);
  const [jobs, setJobs] = useState<MigrationJob[]>([]);
  const [host, setHost] = useState("");
  const [mode, setMode] = useState<"compose" | "systemd">("systemd");
  const [serverUrl, setServerUrl] = useState("");
  const [sshKey, setSshKey] = useState("");
  const [password, setPassword] = useState("");
  const [acceptKey, setAcceptKey] = useState(false);
  const [fingerprint, setFingerprint] = useState("");
  const [stopOld, setStopOld] = useState<"systemd" | "compose" | "none">("systemd");
  const [error, setError] = useState<Error | null>(null);
  const [busy, setBusy] = useState(false);

  const load = () => {
    listMigrationHosts()
      .then(setHosts)
      .catch((e) => {
        setError(e instanceof Error ? e : new Error(String(e)));
        if (e instanceof ApiError && e.status === 401) onError?.(e);
      });
    listMigrations()
      .then(setJobs)
      .catch(() => undefined);
  };
  useEffect(() => {
    load();
    const h = window.setInterval(() => {
      listMigrations()
        .then(setJobs)
        .catch(() => undefined);
    }, 3000);
    return () => window.clearInterval(h);
  }, []);

  const chosen = hosts?.find((h) => h.host === host);
  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    if (!chosen || !serverUrl.trim()) {
      setError(new Error("choose a host and enter the new public URL"));
      return;
    }
    setBusy(true);
    try {
      const job = await startMigration({
        host: chosen.host,
        node_id: chosen.node_id,
        mode,
        server_url: serverUrl.trim(),
        ssh_key: sshKey.trim() || null,
        ssh_password: password || null,
        accept_new_host_key: acceptKey,
        host_key_fingerprint: fingerprint.trim() || null,
        stop_old: stopOld,
      });
      setJobs((prev) => [job, ...prev]);
      setPassword("");
      load();
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="panel">
      <h2>Move control plane</h2>
      <p className="error">
        Destructive: copies the live database, starts a second CP, switches
        every enrolled node to the new URL, then stops the old CP. Requires
        AGENTGRID_MIGRATION_ENABLED=1 on the control plane. Run only when the
        target host is reachable over SSH from this machine.
      </p>
      {error && <ErrorBox err={error} />}
      <form className="form" onSubmit={submit}>
        <label>
          Target host (already provisioned)
          <select value={host} onChange={(e) => setHost(e.target.value)}>
            <option value="">— choose —</option>
            {(hosts ?? []).map((h) => (
              <option key={`${h.host}/${h.name}`} value={h.host}>
                {h.source === "env" ? "env host" : h.name} — {h.host}
                {h.node_status ? ` (${h.node_status})` : ""}
              </option>
            ))}
          </select>
        </label>
        <label>
          New public URL (nodes will dial this)
          <input
            value={serverUrl}
            onChange={(e) => setServerUrl(e.target.value)}
            placeholder="https://cp.example.com"
          />
        </label>
        <label>
          Install mode
          <select value={mode} onChange={(e) => setMode(e.target.value as typeof mode)}>
            <option value="systemd">systemd + binary</option>
            <option value="compose">Docker Compose</option>
          </select>
        </label>
        {chosen?.source === "env" && (
          <p className="muted">
            This host comes from AGENTGRID_* / AG_REMOTE_* on the control plane.
            SSH credentials below are ignored; the server uses its configured key.
          </p>
        )}
        <label>
          SSH private key path (empty = agent/default)
          <input value={sshKey} onChange={(e) => setSshKey(e.target.value)} />
        </label>
        <label>
          SSH password (write-only, never stored)
          <input type="password" value={password} onChange={(e) => setPassword(e.target.value)} />
        </label>
        <label className="check">
          <input
            type="checkbox"
            checked={acceptKey}
            onChange={(e) => setAcceptKey(e.target.checked)}
          />
          Accept an unknown host key on first connect
        </label>
        <label>
          Pin host key fingerprint (overrides checkbox)
          <input
            value={fingerprint}
            onChange={(e) => setFingerprint(e.target.value)}
            placeholder="SHA256:…"
          />
        </label>
        <label>
          Stop the old CP
          <select value={stopOld} onChange={(e) => setStopOld(e.target.value as typeof stopOld)}>
            <option value="systemd">systemd service</option>
            <option value="compose">docker compose down</option>
            <option value="none">leave it running</option>
          </select>
        </label>
        <button type="submit" disabled={busy || !chosen}>{busy ? "Starting…" : "Migrate CP"}</button>
      </form>

      <h3>Jobs</h3>
      {hosts === null && jobs.length === 0 ? (
        <Loading>Loading…</Loading>
      ) : jobs.length === 0 ? (
        <p className="muted">No migrations yet.</p>
      ) : (
        <ul>
          {jobs.map((j) => (
            <li key={j.id}>
              <strong>{j.host}</strong> → {j.server_url} — {j.state}
              {j.error && <div className="error">{j.error}</div>}
              <ul>
                {j.steps.map((s, i) => (
                  <li key={i}>{s}</li>
                ))}
              </ul>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
