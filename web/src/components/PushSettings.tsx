import { useEffect, useState } from "react";
import { projectPushSettings, PushSettings as Settings, PushMode, RepositoryView } from "../api";
import { ErrorBox } from "./util";

export default function PushSettings({ repo, onReady, disabled }: {
  repo: RepositoryView;
  onReady?: (mode: Settings | null) => void;
  disabled?: boolean;
}) {
  const [saved, setSaved] = useState<Settings | null>(null);
  const [draft, setDraft] = useState<Settings | null>(null);
  const [error, setError] = useState<Error | null>(null);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const [reload, setReload] = useState(0);

  useEffect(() => {
    let active = true;
    setError(null);
    projectPushSettings(repo.name).then(mode => {
      if (!active) return;
      setSaved(mode);
      setDraft(mode);
    }).catch(e => { if (active) setError(e); });
    return () => { active = false; };
  }, [repo.name, reload]);

  useEffect(() => {
    onReady?.(!busy && draft === saved ? saved : null);
  }, [busy, draft, saved, onReady]);

  async function save() {
    if (!draft) return;
    setBusy(true);
    setError(null);
    try {
      const mode = await projectPushSettings(repo.name, draft);
      setSaved(mode);
      setDraft(mode);
      setNotice("Saved for new web and Telegram assemblies.");
    } catch (e) {
      setError(e as Error);
    } finally {
      setBusy(false);
    }
  }

  return (
    <fieldset className="push-settings form" disabled={busy || disabled}>
      <legend>Project push settings</legend>
      {error && <ErrorBox err={error} />}
      {!draft ? error
        ? <button type="button" onClick={() => setReload(n => n + 1)}>Retry</button>
        : <span role="status">Loading push settings…</span>
      : <>
        <label>Push destination
          <select value={draft.mode} onChange={e => {
            const mode = e.target.value as PushMode;
            setDraft({ ...draft, mode });
            setNotice("");
            setError(null);
          }}>
            <option value="default">Default branch · {repo.default_branch}</option>
            <option value="branch">Separate branch · assembly/&lt;run-id&gt;</option>
            <option value="off">Off · keep changes on the node</option>
          </select>
        </label>
        <div className="muted">
          {draft.mode === "off" ? "No automatic push. Download changes from the run."
            : !/^(https:\/\/github\.com\/|git@github\.com:|ssh:\/\/git@github\.com\/)/.test(repo.git_url)
              ? "Automatic push requires a GitHub remote. This project will keep changes locally."
              : draft.mode === "branch" ? "Create a branch for each successful run. The default branch stays unchanged."
              : <>Push directly to <strong>{repo.default_branch}</strong> without opening a pull request. Conflicting updates are rejected.</>}
        </div>
        <label>Publication approval
          <select value={draft.approval} disabled={draft.mode === "off"} onChange={e => {
            setDraft({ ...draft, approval: e.target.value as Settings["approval"] });
            setNotice("");
            setError(null);
          }}>
            <option value="automatic">Automatic after successful checks</option>
            <option value="verifier">Require final verifier approval</option>
            <option value="manual">Require manual approval and final verification</option>
          </select>
        </label>
        {draft.mode !== "off" && draft.approval === "manual" &&
          <div className="muted">Review the assembled changes in Approvals before final verification. Requests expire after 24 hours.</div>}
        <div className="push-actions">
          <button type="button" disabled={draft === saved} onClick={save}>
            {busy ? "Saving…" : "Save push settings"}
          </button>
          <span role="status">{draft !== saved ? "Unsaved project setting" : notice}</span>
        </div>
      </>}
    </fieldset>
  );
}
