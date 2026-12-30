import { useEffect, useState } from "react";
import { ApiError, createAssembly, listRepos, projectPushSettings, PushSettings as Settings, PushMode, RepositoryView } from "../api";
import PushSettings from "./PushSettings";
import { ErrorBox } from "./util";

export interface AssemblyForm {
  goal: string;
  adapter: string;
  repository: string;
  autoApprove: boolean;
  githubPush: boolean;
  pushMode?: PushMode | null;
  githubRepo: string;
  githubIssue: string;
  githubCreate: boolean;
  frontAdapter: string;
  frontModel: string;
  brainAdapter: string;
  brainModel: string;
  watchdogAfter: number;
  postMergeReview: boolean;
  monitorInterval: number;
}

/// Pure body builder for `POST /v1/assembly` (unit-tested; the component
/// only wires inputs). Empty optionals are dropped so the server defaults
/// apply (mock adapter, manual approval, no write-back).
export function buildAssemblyBody(f: AssemblyForm): Record<string, unknown> {
  const body: Record<string, unknown> = { goal: f.goal.trim() };
  if (f.repository.trim()) body.repository = f.repository.trim();
  if (f.adapter.trim()) body.adapter = f.adapter.trim();
  if (f.autoApprove) body.auto_approve_plan = true;
  const projectPush = !!f.repository.trim() && !f.githubPush &&
    (f.pushMode === "default" || f.pushMode === "branch");
  if (projectPush) body.auto_push = true;
  if (f.githubPush) {
    body.github_push = true;
    if (f.githubRepo.trim()) body.github_repo = f.githubRepo.trim();
    if (f.githubIssue.trim()) body.github_issue = Number(f.githubIssue);
    if (f.githubCreate) body.github_create = true;
  }
  if (f.frontAdapter.trim()) body.front_adapter = f.frontAdapter.trim();
  if (f.frontModel.trim()) body.front_model = f.frontModel.trim();
  if (f.brainAdapter.trim()) body.brain_adapter = f.brainAdapter.trim();
  if (f.brainModel.trim()) body.brain_model = f.brainModel.trim();
  body.watchdog_after = f.watchdogAfter;
  if (f.postMergeReview) body.post_merge_review = true;
  body.monitor_interval_secs = f.monitorInterval;
  return body;
}

export default function Assembly({
  onCreated,
  onError,
}: {
  onCreated: (runId: string) => void;
  onError: (e: unknown) => void;
}) {
  const [goal, setGoal] = useState("");
  const [adapter, setAdapter] = useState("");
  const [repository, setRepository] = useState("");
  const [autoApprove, setAutoApprove] = useState(false);
  const [repos, setRepos] = useState<RepositoryView[]>([]);
  const [settings, setSettings] = useState<Settings | null>(null);
  const pushMode = settings?.mode ?? null;
  const [publish, setPublish] = useState("project");
  const githubPush = publish === "collector";
  const project = repos.find(r => r.name === repository);
  const useProject = !!project && publish === "project";
  const projectPush = useProject && !!pushMode && pushMode !== "off";
  const [githubRepo, setGithubRepo] = useState("");
  const [githubIssue, setGithubIssue] = useState("");
  const [githubCreate, setGithubCreate] = useState(false);
  const [frontAdapter, setFrontAdapter] = useState("");
  const [frontModel, setFrontModel] = useState("");
  const [brainAdapter, setBrainAdapter] = useState("");
  const [brainModel, setBrainModel] = useState("");
  const [watchdogAfter, setWatchdogAfter] = useState(100);
  const [postMergeReview, setPostMergeReview] = useState(false);
  const [monitorInterval, setMonitorInterval] = useState(90);
  const [error, setError] = useState<Error | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    listRepos().then(setRepos).catch(setError);
  }, []);

  const body = buildAssemblyBody({
    goal, adapter, repository, autoApprove, githubPush, githubRepo, githubIssue,
    githubCreate, frontAdapter, frontModel, brainAdapter, brainModel, watchdogAfter,
    postMergeReview: !projectPush && postMergeReview, monitorInterval, pushMode: useProject ? pushMode : null,
  });

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    if (!goal.trim()) {
      setError(new Error("Goal is required."));
      return;
    }
    if (useProject && !pushMode) return;
    if (githubPush && !githubRepo.trim()) {
      setError(new Error("Enter the GitHub repository for collector publication."));
      return;
    }
    if (githubPush && githubIssue.trim() && !/^\d+$/.test(githubIssue.trim())) {
      setError(new Error("GitHub issue must be a positive number."));
      return;
    }
    setBusy(true);
    try {
      const current = useProject ? await projectPushSettings(repository) : null;
      if (current && (current.mode !== pushMode || current.approval !== settings?.approval)) {
        setError(new Error("Push settings changed. Select the project again to review the current mode."));
        return;
      }
      const run = await createAssembly(body);
      onCreated(run.id);
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) onError(err);
      else setError(err as Error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="newtask">
      <h2>Assemble project</h2>
      <p>
        Choose a project and describe your goal. Workers follow the approved plan,
        then a collector combines their changes for review.
      </p>
      {error && <ErrorBox err={error} />}
      <form onSubmit={submit} className="form">
        <label>
          Goal
          <textarea
            value={goal}
            onChange={(e) => setGoal(e.target.value)}
            rows={4}
            placeholder="Build a static blog with an RSS feed"
          />
        </label>
        <label>
          Adapter (architect + workers; empty = mock)
          <input
            value={adapter}
            onChange={(e) => setAdapter(e.target.value)}
            placeholder="claude"
          />
        </label>
        <label>
          Project
          <select value={repository} disabled={busy} onChange={e => {
            setRepository(e.target.value);
            setPublish("project");
            setSettings(null);
            setError(null);
          }}>
            <option value="">No project · plain directory</option>
            {repos.map(r => <option key={r.id} value={r.name}>{r.name}</option>)}
          </select>
        </label>
        <label>
          Publication for this run
          <select value={publish} disabled={busy} onChange={e => {
            setPublish(e.target.value);
            setSettings(null);
            setError(null);
          }}>
            <option value="project">{project ? "Use project push settings" : "No automatic push"}</option>
            {project && <option value="local">Skip push for this run</option>}
            <option value="collector">Publish via collector · GitHub PR or new repository</option>
          </select>
        </label>
        {project && useProject && <PushSettings key={project.id} repo={project} onReady={setSettings} disabled={busy} />}
        {githubPush && <div className="form advanced">
          <strong>Collector publication</strong>
          <span className="muted">The collector pushes before final review. Project push settings do not apply.</span>
          <label>
            Repository (owner/name)
            <input
              value={githubRepo}
              onChange={(e) => setGithubRepo(e.target.value)}
              placeholder="acme/blog"
            />
          </label>
          <label>
            Issue number to report on (optional)
            <input
              value={githubIssue}
              onChange={(e) => setGithubIssue(e.target.value)}
              placeholder="7"
            />
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={githubCreate}
              onChange={(e) => setGithubCreate(e.target.checked)}
            />
            Create remote if missing (private)
          </label>
        </div>}
        <label className="check">
          <input
            type="checkbox"
            checked={autoApprove}
            onChange={(e) => setAutoApprove(e.target.checked)}
          />
          Auto-approve plan (skip the PlanReady pause; audited)
        </label>
        {!projectPush && <label className="check">
          <input type="checkbox" checked={postMergeReview} onChange={e => setPostMergeReview(e.target.checked)} />
          Final review after merge
        </label>}
        <details>
          <summary>Front door (cheap) / brain (smart) models</summary>
          <label>
            Front adapter (empty = adapter above)
            <input
              value={frontAdapter}
              onChange={(e) => setFrontAdapter(e.target.value)}
              placeholder="opencode"
            />
          </label>
          <label>
            Front model (empty = node default)
            <input
              value={frontModel}
              onChange={(e) => setFrontModel(e.target.value)}
              placeholder="anthropic/claude-haiku"
            />
          </label>
          <label>
            Brain adapter (empty = adapter above)
            <input
              value={brainAdapter}
              onChange={(e) => setBrainAdapter(e.target.value)}
              placeholder="opencode"
            />
          </label>
          <label>
            Brain model (empty = node default)
            <input
              value={brainModel}
              onChange={(e) => setBrainModel(e.target.value)}
              placeholder="openai/gpt-5"
            />
          </label>
          <label>
            Worker retries before reception review (0–100)
            <input
              type="number"
              min={0}
              max={100}
              value={watchdogAfter}
              onChange={(e) => setWatchdogAfter(Number(e.target.value) || 0)}
            />
          </label>
          <label>
            Front-model health check, seconds (0 = off)
            <input
              type="number"
              min={0}
              max={86400}
              value={monitorInterval}
              onChange={(e) => setMonitorInterval(Number(e.target.value) || 0)}
            />
          </label>
        </details>
        <button type="submit" disabled={busy || (useProject && !pushMode)}>
          {busy ? "Starting…" : "Assemble"}
        </button>
      </form>
      <details>
        <summary>Request preview</summary>
        <pre>{JSON.stringify(body, null, 2)}</pre>
      </details>
    </section>
  );
}
