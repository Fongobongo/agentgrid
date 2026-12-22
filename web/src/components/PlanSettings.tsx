import { useEffect, useState } from "react";
import { ApiError, ProjectPlans, projectPlans } from "../api";
import { ErrorBox } from "./util";

export default function PlanSettings({ repo, disabled }: { repo: string; disabled: boolean }) {
  const [saved, setSaved] = useState<ProjectPlans | null>(null);
  const [draft, setDraft] = useState("");
  const [error, setError] = useState<Error | null>(null);
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(true);
  const [refresh, setRefresh] = useState(0);

  useEffect(() => {
    let active = true;
    setBusy(true);
    setError(null);
    setNotice("");
    projectPlans(repo).then(value => {
      if (!active) return;
      setSaved(value);
      setDraft(value.manual.join("\n"));
    }).catch(e => { if (active) setError(e); })
      .finally(() => { if (active) setBusy(false); });
    return () => { active = false; };
  }, [repo, refresh]);

  const paths = [...new Set(draft.split("\n").map(p => p.trim()).filter(Boolean))];
  const dirty = saved && paths.join("\n") !== saved.manual.join("\n");
  const invalid = paths.length > 32 || paths.some(p => new TextEncoder().encode(p).length > 512 ||
    /[\\:]/.test(p) || p.split("/").some(part => ["", ".", "..", ".git"].includes(part.toLowerCase())));

  async function save() {
    if (!saved || invalid) return;
    setBusy(true);
    setError(null);
    try {
      const value = await projectPlans(repo, { revision: saved.revision, manual: paths });
      setSaved(value);
      setDraft(value.manual.join("\n"));
      setNotice("Saved. The next plan request will check the repository.");
    } catch (e) {
      setError(e instanceof ApiError && e.status === 409
        ? new Error("Plan settings changed. Reload before editing again.") : e as Error);
    } finally { setBusy(false); }
  }

  return <fieldset className="push-settings form" disabled={busy || disabled}>
    <legend>Project plans</legend>
    {error && <ErrorBox err={error} />}
    {saved && <>
      <label>Plan files · one repository-relative path per line
        <textarea rows={3} value={draft} placeholder="Automatic discovery"
          onChange={e => { setDraft(e.target.value); setNotice(""); }} />
      </label>
      <div className="muted">Leave empty to find plans automatically. Set paths to limit work to selected files.</div>
      {invalid && <div role="alert">Use up to 32 relative paths without parent directories or drive letters.</div>}
      {saved.scan ? <>
        <strong>Last scan</strong>
        {saved.scan.missing.map(p => <div key={p}>Missing · <code>{p}</code></div>)}
        {!saved.scan.paths.length && <span>No plans found.</span>}
        {saved.scan.paths.map(p => <div key={p}><code>{p}</code>
          {!paths.includes(p) && <button type="button" onClick={() => {
            setDraft([...paths, p].join("\n")); setNotice("");
          }}>Add to selection</button>}
        </div>)}
        {saved.scan.truncated && <span>Partial scan. Specify files above to narrow the search.</span>}
      </> : <span className="muted">Ask about next steps in project chat to run a scan.</span>}
    </>}
    <div className="push-actions">
      <button type="button" disabled={!dirty || invalid} onClick={save}>Save plan files</button>
      <button type="button" onClick={() => setRefresh(n => n + 1)}>{dirty ? "Discard edits and reload" : "Reload"}</button>
      <span role="status">{busy ? "Working…" : notice}</span>
    </div>
  </fieldset>;
}
