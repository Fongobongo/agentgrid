import { useEffect, useRef, useState } from 'react';
import {
  ApiError,
  WorkflowRun,
  WorkflowProjection,
  StepProjection,
  BudgetSnapshot,
  listWorkflowRuns,
  getWorkflowProjection,
  cancelWorkflowRun,
  approveWorkflowPlan,
  listRepos,
} from '../api';
import { useLiveRefresh, statusClass as sharedStatusClass } from './util';

// Stage 11.6: workflow run viewer with a DAG. Layers are computed by
// dependency depth from `depends_on`. Leaves render rightmost; the run id,
// status, and per-step verdict (role, node, attempts, error) are shown.

function statusClass(status: string): string {
  const s = status.toLowerCase();
  if (s === 'succeeded' || s === 'completed') return 'ok';
  if (s === 'failed' || s === 'cancelled') return 'err';
  if (s === 'blocked' || s === 'paused') return 'warn';
  if (s === 'running' || s === 'ready') return 'run';
  return 'idle';
}

// Assign each step a layer = 1 + max(layer of its deps); roots on layer 0.
function layers(steps: StepProjection[]): StepProjection[][] {
  const byId = new Map(steps.map((s) => [s.step_id, s]));
  const cache = new Map<string, number>();
  const depth = (id: string): number => {
    const cached = cache.get(id);
    if (cached !== undefined) return cached;
    const s = byId.get(id);
    if (!s || s.depends_on.length === 0) {
      cache.set(id, 0);
      return 0;
    }
    const d = 1 + Math.max(...s.depends_on.map((d) => depth(d)));
    cache.set(id, d);
    return d;
  };
  const cols = new Map<number, StepProjection[]>();
  for (const s of steps) {
    const d = depth(s.step_id);
    if (!cols.has(d)) cols.set(d, []);
    cols.get(d)!.push(s);
  }
  return [...cols.keys()].sort((a, b) => a - b).map((k) => cols.get(k)!);
}

function StepCard({ s, repoUrl }: { s: StepProjection; repoUrl?: string | null }) {
  const publication = s.publication;
  const pushed = publication?.status === 'pushed' && publication.sha === s.commit_sha;
  // Plan 3.3: diff link — https repo URLs get a /commit/<sha> page; anything
  // else (ssh/local remotes) falls back to showing the bare SHA.
  const commitHref = publication
    ? pushed && publication.repository
      ? `https://github.com/${publication.repository}/commit/${publication.sha}`
      : null
    :
    s.commit_sha && repoUrl && /^https?:\/\//.test(repoUrl)
      ? `${repoUrl.replace(/\.git$/, '').replace(/\/$/, '')}/commit/${s.commit_sha}`
      : null;
  return (
    <div className={`wf-step ${statusClass(s.status)}`}>
      <div className="wf-head">
        <span className="wf-role">{s.role}</span>
        <span className={`wf-verdict ${statusClass(s.verdict)}`}>{s.verdict}</span>
      </div>
      <div className="wf-id" title={s.step_id}>{s.step_id}</div>
      <div className="wf-meta">
        <span className="wf-status">{s.status}</span>
        {s.attempts > 0 && <span className="wf-attempts">attempts: {s.attempts}</span>}
      </div>
      {s.node_id && <div className="wf-line">node: {s.node_id}</div>}
      {s.error_code && <div className="wf-line err">err: {s.error_code}</div>}
      {s.prompt && (
        <div className="wf-line wf-prompt" title={s.prompt}>
          prompt: {s.prompt.length > 80 ? `${s.prompt.slice(0, 80)}…` : s.prompt}
        </div>
      )}
      {s.result && (
        <div className="wf-line wf-result" title={s.result}>
          result: {s.result.length > 120 ? `${s.result.slice(0, 120)}…` : s.result}
        </div>
      )}
      {publication && (
        <div className={pushed ? "wf-line" : "wf-line err"}>
          {pushed ? `Pushed to ${publication.branch}`
            : publication.status === "unsupported" ? "Push unavailable for this remote"
            : `Push to ${publication.branch} not confirmed`}
        </div>
      )}
      {s.has_patch && s.task_id && (
        <a className="wf-line" download="changes.patch" onClick={e => e.stopPropagation()}
          href={`/v1/tasks/${encodeURIComponent(s.task_id)}/artifacts/changes.patch`}>
          Download patch
        </a>
      )}
      {s.commit_sha && (
        <div className="wf-line">
          {commitHref ? (
            <a className="mono" href={commitHref} target="_blank" rel="noreferrer" onClick={(e) => e.stopPropagation()}>
              commit {s.commit_sha.slice(0, 8)} ↗
            </a>
          ) : (
            <span className="mono">commit {s.commit_sha.slice(0, 8)}</span>
          )}
          {s.task_id && (
            <>
              {' · '}
              <a className="mono" href={`#/task/${s.task_id}`} onClick={(e) => e.stopPropagation()}>
                task ↗
              </a>
            </>
          )}
        </div>
      )}
    </div>
  );
}

function Dag({ proj, repoUrl }: { proj: WorkflowProjection; repoUrl?: string | null }) {
  const cols = layers(proj.steps);
  if (cols.length === 0) return <div className="wf-empty">no steps</div>;
  return (
    <div className="wf-dag">
      {cols.map((col, i) => (
        <div className="wf-col" key={i}>
          {col.map((s) => (
            <StepCard key={s.step_id} s={s} repoUrl={repoUrl} />
          ))}
        </div>
      ))}
    </div>
  );
}

// Stage 11.6 follow-up: span waterfall (timeline by time). Each step is a bar
// positioned on a time axis by started_at..finished_at; steps still pending or
// running render at the run's current time (running) or as a stub (pending).
function tsMs(s: string | null | undefined): number | null {
  if (!s) return null;
  const t = Date.parse(s);
  return Number.isNaN(t) ? null : t;
}

function Waterfall({ proj }: { proj: WorkflowProjection }) {
  const steps = proj.steps;
  if (steps.length === 0) return <div className="wf-empty">no steps</div>;
  const now = Date.now();
  // Determine the time span: earliest start..latest finish (or now if any
  // step is still in-flight). Pending steps with no timing are omitted from
  // the axis but still listed as stubs.
  const spans = steps.map((s) => {
    const start = tsMs(s.started_at);
    const fin = tsMs(s.finished_at);
    return { s, start, fin };
  });
  const startMin = Math.min(
    ...spans.filter((x) => x.start !== null).map((x) => x.start as number),
    now,
  );
  const endMax = Math.max(
    ...spans.filter((x) => x.fin !== null).map((x) => x.fin as number),
    now,
  );
  const span = Math.max(endMax - startMin, 1);
  return (
    <div className="wf-waterfall">
      {spans.map(({ s, start, fin }) => {
        if (start === null) {
          return (
            <div className="wf-wf-row" key={s.step_id}>
              <span className="wf-wf-label mono">{s.step_id}</span>
              <div className="wf-wf-track">
                <span className={`wf-wf-stub ${statusClass(s.status)}`}>{s.status}</span>
              </div>
            </div>
          );
        }
        const end = fin ?? now;
        const leftPct = ((start - startMin) / span) * 100;
        const widthPct = Math.max(((end - start) / span) * 100, 1);
        return (
          <div className="wf-wf-row" key={s.step_id}>
            <span className="wf-wf-label mono">{s.step_id}</span>
            <div className="wf-wf-track">
              <span
                className={`wf-wf-bar ${statusClass(s.status)}`}
                style={{ left: `${leftPct}%`, width: `${widthPct}%` }}
                title={`${s.role} · ${s.status}${s.started_at ? ` · ${s.started_at}` : ''}${s.finished_at ? ` → ${s.finished_at}` : ''}`}
              >
                {s.role}
              </span>
            </div>
          </div>
        );
      })}
    </div>
  );
}

export function WorkflowsList({ onOpen }: { onOpen: (id: string) => void }) {
  const [runs, setRuns] = useState<WorkflowRun[] | null>(null);
  const [err, setErr] = useState<string | null>(null);

  const load = () => {
    listWorkflowRuns()
      .then((r) => {
        setErr(null);
        setRuns(r);
      })
      .catch((e) => setErr(e instanceof ApiError ? `load failed (${e.status})` : String(e)));
  };

  useEffect(load, []);
  useLiveRefresh(load);

  if (err && !runs) return <div className="error">{err}</div>;
  if (!runs) return <div className="loading">loading…</div>;
  if (runs.length === 0) return <div className="empty">no workflow runs</div>;

  return (
    <div className="runs">
      <h2>Workflow Runs</h2>
      {err && <div className="error">{err}</div>}
      <table className="runs-table">
        <thead>
          <tr>
            <th>Run</th>
            <th>Status</th>
            <th>Template</th>
            <th>Created</th>
            <th>Finished</th>
          </tr>
        </thead>
        <tbody>
          {runs.map((r) => (
            <tr key={r.id} className="run-row" onClick={() => onOpen(r.id)}>
              <td className="mono">{r.id.slice(0, 8)}</td>
              <td className={statusClass(r.status)}>{r.status}</td>
              <td className="mono">{r.template_id.slice(0, 8)}</td>
              <td>{r.created_at}</td>
              <td>{r.finished_at ?? '—'}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function WorkflowDetails({ runId }: { runId: string }) {
  const [proj, setProj] = useState<WorkflowProjection | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [view, setView] = useState<'dag' | 'waterfall'>('dag');
  const [repoUrl, setRepoUrl] = useState<string | null>(null);
  const repoResolved = useRef(false);

  const load = () => {
    getWorkflowProjection(runId)
      .then((p) => {
        setProj(p);
        setErr(null);
        // Plan 3.3: resolve the repo's git_url once for commit diff links.
        if (p.run.repository && !repoResolved.current) {
          repoResolved.current = true;
          const want = p.run.repository;
          listRepos()
            .then((repos) => setRepoUrl(repos.find((r) => r.name === want)?.git_url ?? ''))
            .catch(() => setRepoUrl(''));
        }
      })
      .catch((e) => setErr(e instanceof ApiError ? `load failed (${e.status})` : String(e)));
  };

  const terminal = ['succeeded', 'failed', 'cancelled', 'blocked'].includes(
    (proj?.run.status ?? '').toLowerCase(),
  );

  useEffect(load, []); // eslint-disable-line react-hooks/exhaustive-deps
  useLiveRefresh(load);

  const cancel = () => {
    cancelWorkflowRun(runId).then(load).catch((e) => setErr(String(e)));
  };

  const approve = () => {
    approveWorkflowPlan(runId).then(load).catch((e) => setErr(String(e)));
  };

  if (err && !proj) return <div className="error">{err}</div>;
  if (!proj) return <div className="loading">loading…</div>;

  const run = proj.run;
  return (
    <div className="wf-detail">
      <div className="wf-summary">
        <h2>Run <span className="mono">{run.id.slice(0, 8)}</span></h2>
        <div className="wf-badges">
          {/* Shared badge vocabulary (util.statusClass) — the local wf-*
              variant lacks `.err`/`.run` badge styles, so failed/running
              runs rendered unstyled here. */}
          <span className={`badge ${sharedStatusClass(run.status)}`}>{run.status}</span>
          {run.repository && <span className="badge">repo: {run.repository}</span>}
          {run.base_commit && <span className="badge mono">base: {run.base_commit.slice(0, 8)}</span>}
          {run.status.toLowerCase() === 'plan_ready' && (
            <button className="navbtn" onClick={approve}>Approve plan</button>
          )}
          {!(terminal || run.status === 'plan_ready') && (
            <button className="navbtn danger" onClick={cancel}>Cancel</button>
          )}
        </div>
        {err && <div className="error">{err}</div>}
      </div>
      {run.status.toLowerCase() === 'plan_ready' && proj.pending_plan && (
        <details className="wf-plan" open>
          <summary>Pending plan (review, then approve)</summary>
          <pre className="mono">{proj.pending_plan}</pre>
        </details>
      )}
      {proj.budget && <BudgetBlock snap={proj.budget} />}
      <div className="wf-view-toggle">
        <button className={view === 'dag' ? 'navbtn active' : 'navbtn'} onClick={() => setView('dag')}>DAG</button>
        <button className={view === 'waterfall' ? 'navbtn active' : 'navbtn'} onClick={() => setView('waterfall')}>Timeline</button>
      </div>
      {view === 'dag' ? <Dag proj={proj} repoUrl={repoUrl} /> : <Waterfall proj={proj} />}
    </div>
  );
}

function BudgetBlock({ snap }: { snap: BudgetSnapshot }) {
  const limits = snap.limits;
  const rows: { name: string; lim: number; used: number }[] = (
    [
      ['max_messages', limits.max_messages ?? -1, snap.usage.messages],
      ['max_rounds', limits.max_rounds ?? -1, snap.usage.rounds],
      ['max_bytes', limits.max_bytes ?? -1, snap.usage.bytes],
      ['max_tokens', limits.max_tokens ?? -1, snap.usage.tokens],
      ['max_cost_cents', limits.max_cost_cents ?? -1, snap.usage.cost_cents],
      ['max_wall_seconds', limits.max_wall_seconds ?? -1, snap.usage.wall_seconds],
      ['max_repeated_handoffs', limits.max_repeated_handoffs ?? -1, snap.usage.repeated_handoffs],
    ] as [string, number, number][]
  )
    .filter((r) => r[1] >= 0)
    .map((r) => ({ name: r[0], lim: r[1], used: r[2] }));
  if (rows.length === 0) return null;
  return (
    <div className={`wf-budget ${snap.breach ? 'err' : ''}`}>
      <h3>Budget</h3>
      {snap.breach && (
        <div className="wf-breach">BREACH: {snap.breach.field} = {snap.breach.observed} {'>'} {snap.breach.limit}</div>
      )}
      <table className="budget-table">
        <thead><tr><th>limit</th><th>used</th><th>%</th></tr></thead>
        <tbody>
          {rows.map((r) => {
            const ratio = r.lim > 0 ? r.used / r.lim : 0;
            const over = r.used > r.lim;
            return (
              <tr key={r.name} className={over ? 'err' : ratio > 0.8 ? 'warn' : ''}>
                <td className="mono">{r.name}</td>
                <td className="mono">{r.used} {'/'} {r.lim}</td>
                <td className="mono">{Math.round(ratio * 100)}%</td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
