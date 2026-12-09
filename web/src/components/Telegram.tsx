import { useEffect, useState } from "react";
import {
  ApiError,
  createProject,
  getGatewayLogs,
  getGatewayStatus,
  getProjectSelection,
  getRoleModel,
  getTelegramIntegration,
  listRepos,
  listSttModels,
  selectSttModel,
  setupSttModel,
  addSttModel,
  setProjectSelection,
  setupAdapters,
  startGateway,
  stopGateway,
  updateTelegramIntegration,
  type GatewayStatus,
  type RepositoryView,
  type RoleModel,
  type SttModel,
  type TelegramIntegrationView,
} from "../api";
import { ErrorBox, Loading } from "./util";

/** Admin panel for the Telegram chat gateway.
 *
 * The gateway is a separate process; it reads its token and admin chat ids
 * from the control plane with `--from-control-plane`, so changes made here are
 * picked up on its next refresh interval without a restart. The token is
 * write-only: the server returns only a boolean and a four-character tail. */
export default function Telegram({ onError }: { onError?: (e: unknown) => void }) {
  const [cfg, setCfg] = useState<TelegramIntegrationView | null>(null);
  const [enabled, setEnabled] = useState(false);
  const [token, setToken] = useState("");
  const [apiBase, setApiBase] = useState("");
  const [chatIds, setChatIds] = useState("");
  const [autostart, setAutostart] = useState(false);
  const [status, setStatus] = useState<GatewayStatus | null>(null);
  const [frontModel, setFrontModel] = useState<RoleModel | null>(null);
  const [repos, setRepos] = useState<RepositoryView[]>([]);
  const [project, setProject] = useState("");
  const [newProject, setNewProject] = useState("");
  const [installAdapters, setInstallAdapters] = useState(false);
  const [setupAdapter, setSetupAdapter] = useState("dsh");
  const [sttModels, setSttModels] = useState<SttModel[]>([]);
  const [sttSelected, setSttSelected] = useState<number | null>(null);
  const [newSttName, setNewSttName] = useState("");
  const [newSttHf, setNewSttHf] = useState("");
  const [logs, setLogs] = useState("");
  const [error, setError] = useState<Error | null>(null);
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);

  const load = () => {
    getTelegramIntegration()
      .then((c) => {
        setCfg(c);
        setEnabled(c.enabled);
        setApiBase(c.api_base ?? "");
        setChatIds(c.admin_chat_ids.join(", "));
        setAutostart(c.autostart);
      })
      .catch((e) => {
        setError(e instanceof Error ? e : new Error(String(e)));
        if (e instanceof ApiError && e.status === 401) onError?.(e);
      });
  };

  const loadStatus = () => {
    getGatewayStatus()
      .then(setStatus)
      .catch((e) => setError(e instanceof Error ? e : new Error(String(e))));
    getGatewayLogs(100)
      .then(setLogs)
      .catch(() => setLogs(""));
  };
  useEffect(() => {
    load();
    loadStatus();
    getRoleModel("front")
      .then(setFrontModel)
      .catch(() => setFrontModel(null));
    listRepos()
      .then(setRepos)
      .catch((e) => setError(e instanceof Error ? e : new Error(String(e))));
    getProjectSelection()
      .then((p) => setProject(p.repository))
      .catch((e) => setError(e instanceof Error ? e : new Error(String(e))));
    listSttModels()
      .then((c) => {
        setSttModels(c.items);
        setSttSelected(c.selection.model_id);
      })
      .catch((e) => setError(e instanceof Error ? e : new Error(String(e))));
  }, []);

  const saveProject = async () => {
    setError(null);
    setNotice("");
    setBusy(true);
    try {
      await setProjectSelection(project);
      setNotice("Default chat project saved.");
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const createNewProject = async () => {
    setError(null);
    setNotice("");
    if (!newProject.trim()) {
      setError(new Error("project name is required"));
      return;
    }
    setBusy(true);
    try {
      const created = await createProject(newProject.trim());
      setProject(created.name);
      setNewProject("");
      setRepos(await listRepos());
      setNotice(`Project '${created.name}' created at ${created.git_url}.`);
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const setupAllAdapters = async () => {
    setError(null);
    setNotice("");
    setBusy(true);
    try {
      const r = await setupAdapters(installAdapters, undefined, [setupAdapter]);
      setNotice(
        `Setup ${r.job_id} sent to ${r.targets} node(s) (${r.ws_sent} via WS), model ${r.model}.`,
      );
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const saveStt = async () => {
    if (!sttSelected) return;
    setBusy(true);
    try {
      await selectSttModel(sttSelected);
      setNotice(`Default voice model set to #${sttSelected}.`);
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const installStt = async () => {
    setBusy(true);
    try {
      const r = await setupSttModel();
      setNotice(`Installing STT model '${r.model}' on the node (job ${r.job_id}).`);
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const addNewStt = async () => {
    setBusy(true);
    try {
      const m = await addSttModel({
        name: newSttName.trim(),
        hf_id: newSttHf.trim(),
        engine: newSttHf.includes("GigaAM") ? "gigaam" : "faster-whisper",
        label: "custom Hugging Face model",
      });
      setSttModels(await listSttModels().then((c) => c.items));
      setSttSelected(m.id);
      setNewSttName("");
      setNewSttHf("");
      setNotice(`Model '${m.name}' added.`);
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const control = async (kind: "start" | "stop") => {
    setError(null);
    setBusy(true);
    try {
      const next = kind === "start" ? await startGateway() : await stopGateway();
      setStatus(next);
      setNotice(kind === "start" ? "Gateway started." : "Gateway stopped.");
      loadStatus();
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    setNotice("");
    const ids = chatIds
      .split(/[\s,]+/)
      .map((s) => s.trim())
      .filter(Boolean)
      .map(Number);
    if (ids.some((n) => !Number.isInteger(n) || n <= 0)) {
      setError(new Error("chat ids must be positive integers, separated by commas"));
      return;
    }
    setBusy(true);
    try {
      const body = {
        enabled,
        api_base: apiBase,
        admin_chat_ids: ids,
        autostart,
        // An empty input means "keep the stored token"; the Clear button
        // sends an explicit empty string to remove it.
        ...(token.trim() ? { bot_token: token.trim() } : {}),
      };
      const next = await updateTelegramIntegration(body);
      setCfg(next);
      setToken("");
      setNotice("Saved. The gateway picks up the change on its next refresh.");
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };

  const clearToken = async () => {
    setError(null);
    setBusy(true);
    try {
      const next = await updateTelegramIntegration({ bot_token: "" });
      setCfg(next);
      setNotice("Bot token removed.");
    } catch (err) {
      setError(err instanceof Error ? err : new Error(String(err)));
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="panel">
      <h2>Telegram gateway</h2>
      <p className="muted">
        Configure the chat bridge here, then use Start below — the control plane
        launches the separate <code>agentgrid-gateway</code> with{" "}
        <code>--from-control-plane</code>. It reads the token and admin chat ids
        from this control plane and refreshes them at runtime, so a save needs no
        restart. The token is write-only; it is never shown again.
      </p>
      <p className="muted">
        Chat model: {frontModel
          ? <><code>{frontModel.provider}/{frontModel.model}</code> (catalog #{frontModel.id}) — change it in <a href="#/model-catalog">Model catalog → Input / front model</a></>
          : "none selected — new chats fall back to the operator's default adapter"}
      </p>
      <h3>Voice transcription (local STT)</h3>
      <p className="muted">
        Telegram voice notes are downloaded by the gateway, transcribed by a
        local model on a node, and the resulting text is sent to the input model
        as a normal chat turn. Models are Handy-style presets plus custom
        Hugging Face ids (e.g. <code>ai-sage/GigaAM-v4</code>).
      </p>
      <label>
        Default voice model
        <select
          value={sttSelected ?? ""}
          onChange={(e) => setSttSelected(e.target.value ? Number(e.target.value) : null)}
        >
          <option value="">— none —</option>
          {sttModels.map((m) => (
            <option key={m.id} value={m.id}>
              {m.name} — {m.hf_id}
            </option>
          ))}
        </select>
      </label>
      <button type="button" disabled={busy || !sttSelected} onClick={saveStt}>
        Save voice model
      </button>{" "}
      <button type="button" disabled={busy || !sttSelected} onClick={installStt}>
        Install on node
      </button>
      <div className="form">
        <label>
          Custom model name
          <input
            value={newSttName}
            onChange={(e) => setNewSttName(e.target.value)}
            placeholder="my-gigaam"
          />
        </label>
        <label>
          Hugging Face id
          <input
            value={newSttHf}
            onChange={(e) => setNewSttHf(e.target.value)}
            placeholder="ai-sage/GigaAM-v4"
          />
        </label>
        <button type="button" disabled={busy} onClick={addNewStt}>
          Add model
        </button>
      </div>

      <h3>Project directory</h3>
      <p className="muted">
        All chat work is routed to one selected project (a git repository on
        the node). Telegram chats can override it with /project; new chats use
        the default below. A new project creates a fresh local git directory.
      </p>
      <div className="form">
        <label>
          Default project
          <select value={project} onChange={(e) => setProject(e.target.value)}>
            <option value="">— no project —</option>
            {repos.map((r) => (
              <option key={r.id} value={r.name}>{r.name} — {r.git_url}</option>
            ))}
          </select>
        </label>
        <button type="button" disabled={busy} onClick={saveProject}>Save project</button>
        <label>
          New project name
          <input
            value={newProject}
            onChange={(e) => setNewProject(e.target.value)}
            placeholder="my-new-project"
          />
        </label>
        <button type="button" disabled={busy} onClick={createNewProject}>
          Create project
        </button>
      </div>
      <p className="muted">
        Push the selected model's credentials to every online node and configure
        all adapters. Optionally install missing agent CLIs (fixed, allowlisted
        install commands only).
      </p>
      <label>
        Adapter to set up
        <select value={setupAdapter} onChange={(e) => setSetupAdapter(e.target.value)}>
          <option value="dsh">dsh (deepseek harness)</option>
          <option value="opencode">opencode</option>
          <option value="claude">claude</option>
          <option value="codex">codex</option>
          <option value="pi">pi</option>
          <option value="mock">mock</option>
        </select>
      </label>
      <label className="check">
        <input
          type="checkbox"
          checked={installAdapters}
          onChange={(e) => setInstallAdapters(e.target.checked)}
        />
        Install missing CLIs too
      </label>
      <button type="button" disabled={busy} onClick={setupAllAdapters}>
        Setup adapters on all nodes
      </button>
      {error && <ErrorBox err={error} />}
      {notice && <p className="muted">{notice}</p>}
      {cfg === null ? (
        <Loading>Loading…</Loading>
      ) : (
        <form className="form" onSubmit={submit}>
          <label className="check">
            <input
              type="checkbox"
              checked={enabled}
              onChange={(e) => setEnabled(e.target.checked)}
            />
            Enable Telegram gateway
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={autostart}
              onChange={(e) => setAutostart(e.target.checked)}
            />
            Start the gateway automatically with the control plane
          </label>
          <label>
            Bot token from @BotFather (write-only)
            <input
              type="password"
              value={token}
              onChange={(e) => setToken(e.target.value)}
              placeholder={
                cfg.bot_token_set ? `configured, ends in ${cfg.bot_token_tail}` : "123456:ABC..."
              }
            />
          </label>
          <label>
            Bot API base (empty = https://api.telegram.org)
            <input
              value={apiBase}
              onChange={(e) => setApiBase(e.target.value)}
              placeholder="https://api.telegram.org"
            />
          </label>
          <label>
            Admin chat ids (comma separated; from /start in the chat)
            <input
              value={chatIds}
              onChange={(e) => setChatIds(e.target.value)}
              placeholder="123456789, 987654321"
            />
          </label>
          <div>
            <button type="submit" disabled={busy}>
              {busy ? "Saving…" : "Save settings"}
            </button>{" "}
            <button type="button" className="danger" disabled={busy} onClick={clearToken}>
              Clear token
            </button>
          </div>
        </form>
      )}
      <h3>Gateway process</h3>
      <p className="muted">
        {status === null
          ? "Loading process status…"
          : status.running
            ? `running (pid ${status.pid}, started ${status.started_at})`
            : `stopped${status.last_exit ? ` — ${status.last_exit}` : ""}`}
      </p>
      <div>
        <button type="button" disabled={busy} onClick={() => control("start")}>
          {busy ? "Working…" : "Start gateway"}
        </button>{" "}
        <button type="button" className="danger" disabled={busy} onClick={() => control("stop")}>
          Stop gateway
        </button>{" "}
        <button type="button" disabled={busy} onClick={loadStatus}>
          Refresh log
        </button>
      </div>
      {status && (
        <p className="muted">
          binary: <code>{status.bin}</code> · log: <code>{status.log}</code> · CP:{" "}
          <code>{status.server}</code>
        </p>
      )}
      <pre>{logs || "(no log output yet)"}</pre>
      <p className="muted">
        Send <code>/start</code> to the bot to learn your chat id, add it above, save,
        then try <code>/nodes</code>. The gateway needs no inbound port or firewall
        rule — it polls Telegram over HTTPS.
      </p>
    </section>
  );
}
