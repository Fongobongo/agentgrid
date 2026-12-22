import { useEffect, useState } from "react";
import {
  deleteProjectEnv,
  deleteRepository,
  getProjectEnv,
  getProjectPrompt,
  listRepos,
  RepositoryView,
  saveProjectEnv,
  saveProjectPrompt,
} from "../api";
import PushSettings from "./PushSettings";
import PlanSettings from "./PlanSettings";
import { ErrorBox, Loading } from "./util";

/** A project is a registered repository with its own non-secret environment.
 * Every agent task in that repository gets these variables injected; explicit
 * per-task values win. Credential-shaped keys are rejected by the CP/node. */
export default function Projects() {
  const [repos, setRepos] = useState<RepositoryView[] | null>(null);
  const [selected, setSelected] = useState("");
  const [raw, setRaw] = useState("");
  const [promptText, setPromptText] = useState("");
  const [error, setError] = useState<Error | null>(null);
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    listRepos()
      .then(setRepos)
      .catch((e) => setError(e instanceof Error ? e : new Error(String(e))));
  }, []);

  useEffect(() => {
    if (!selected) return;
    getProjectEnv(selected)
      .then((d) =>
        setRaw(
          Object.entries(d.env ?? {})
            .map(([k, v]) => `${k}=${v}`)
            .join("\n"),
        ),
      )
      .catch((e) => setError(e instanceof Error ? e : new Error(String(e))));
    getProjectPrompt(selected)
      .then((d) => setPromptText(d.system_prompt ?? ""))
      .catch((e) => setError(e instanceof Error ? e : new Error(String(e))));
  }, [selected]);

  const project = repos?.find(r => r.name === selected);

  const parse = (): Record<string, string> | null => {
    const env: Record<string, string> = {};
    for (const line of raw.split("\n")) {
      const trimmed = line.trim();
      if (!trimmed || trimmed.startsWith("#")) continue;
      const i = trimmed.indexOf("=");
      if (i <= 0) {
        setError(new Error(`invalid line: ${trimmed}`));
        return null;
      }
      env[trimmed.slice(0, i).trim()] = trimmed.slice(i + 1).trim();
    }
    return env;
  };

  const save = async () => {
    const env = parse();
    if (!env || !selected) return;
    setError(null);
    setBusy(true);
    try {
      await saveProjectEnv(selected, env);
      setNotice(`Environment saved for ${selected}.`);
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const savePrompt = async () => {
    if (!selected) return;
    setError(null);
    setBusy(true);
    try {
      await saveProjectPrompt(selected, promptText);
      setNotice(`Agent rules saved for ${selected}.`);
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    const project = repos?.find((r) => r.name === selected);
    if (!project || !window.confirm(`Delete project ${project.name} and its agent containers?`)) return;
    setBusy(true);
    setError(null);
    try {
      await deleteRepository(project.id);
      setRepos((current) => current?.filter((r) => r.id !== project.id) ?? []);
      setSelected("");
      setRaw("");
      setPromptText("");
      setNotice(`Project ${project.name} deleted.`);
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  const clear = async () => {
    if (!selected) return;
    setBusy(true);
    try {
      await deleteProjectEnv(selected);
      setRaw("");
      setNotice(`Environment cleared for ${selected}.`);
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  return (
    <section>
      <h2>Projects</h2>
      <p className="muted">
        Select a project to configure GitHub publication, environment variables and agent rules.
      </p>
      {error && <ErrorBox err={error} />}
      {notice && <p>{notice}</p>}
      {repos === null ? (
        <Loading />
      ) : repos.length === 0 ? (
        <p className="muted">No projects registered yet.</p>
      ) : (
        <div style={{ display: "flex", gap: 16, flexWrap: "wrap" }}>
          <table style={{ minWidth: 260 }}>
            <thead>
              <tr>
                <th>Project</th>
                <th>Branch</th>
              </tr>
            </thead>
            <tbody>
              {repos.map((r) => (
                <tr
                  key={r.id}
                  onClick={() => {
                    setSelected(r.name);
                    setNotice("");
                  }}
                  style={{
                    cursor: "pointer",
                    background: selected === r.name ? "var(--bg2)" : undefined,
                  }}
                >
                  <td>{r.name}</td>
                  <td>{r.default_branch}</td>
                </tr>
              ))}
            </tbody>
          </table>
          <div style={{ flex: 1, minWidth: 320 }}>
            <h3>{selected || "Select a project"}</h3>
            {project && <PushSettings key={project.id} repo={project} disabled={busy} />}
            {project && <PlanSettings key={`plans-${project.id}`} repo={project.name} disabled={busy} />}
            <button type="button" disabled={busy || !selected} onClick={remove}>
              Delete project
            </button>
            <label>
              Environment (one KEY=VALUE per line)
              <textarea
                rows={10}
                value={raw}
                placeholder={"RUST_LOG=info\nCI=1"}
                onChange={(e) => setRaw(e.target.value)}
              />
            </label>
            <div style={{ display: "flex", gap: 8, marginTop: 8 }}>
              <button type="button" disabled={busy || !selected} onClick={save}>
                Save environment
              </button>
              <button type="button" disabled={busy || !selected} onClick={clear}>
                Clear environment
              </button>
            </div>
            <h3>Agent rules (system prompt)</h3>
            <p className="muted">
              Empty = use the CP default profile from Settings → Profiles.
            </p>
            <label>
              System prompt
              <textarea
                rows={8}
                value={promptText}
                placeholder="Rules for every agent working on this project…"
                onChange={(e) => setPromptText(e.target.value)}
              />
            </label>
            <div style={{ display: "flex", gap: 8, marginTop: 8 }}>
              <button type="button" disabled={busy || !selected} onClick={savePrompt}>
                Save prompt
              </button>
              <button
                type="button"
                disabled={busy || !selected}
                onClick={() => setPromptText("")}
              >
                Clear text
              </button>
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
