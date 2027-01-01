// API client for the agentgrid control plane (Stage 2.5 cookie auth).
// The JWT travels in an HttpOnly + SameSite=Strict cookie set by /v1/auth/login
// (and /setup); all requests send `credentials: include` so the cookie rides
// along. No token is stored in localStorage (XSS-safe). An in-memory flag tracks
// whether the browser is authed so the UI can show the login screen.

let authed = false;
export function isAuthed(): boolean {
  return authed;
}
export function markAuthed() {
  authed = true;
}
export function markUnauthed() {
  authed = false;
}

export interface TaskView {
  id: string;
  repository: string;
  prompt: string;
  adapter: string;
  status: string;
  created_at: string;
  finished_at: string | null;
  assigned_attempt_id: string | null;
  validation_command?: string | null;
  // Hardening P2 item 36: security profile of the latest attempt.
  security_profile?: string | null;
  // Competitor-gap feature (GitHub write-back): informational echo.
  github_repo?: string | null;
  github_issue?: number | null;
  github_base_ref?: string | null;
  // Competitor-gap feature (convergence metrics): attempt this task was
  // reworked from, if any.
  rework_of?: string | null;
  // Competitor-gap feature (task-level auto-retry): total attempts allowed
  // (1 = no auto-retry). Only present when > 1.
  max_attempts?: number;
}

export interface NodeView {
  id: string;
  name: string;
  status: string;
  adapters: string[];
  repositories: string[];
  max_concurrency: number;
  active_attempts: number;
  last_heartbeat_at: string;
  agent_version: string;
  load_avg: number;
  free_disk_mb: number;
  mem_available_mb?: number;
  // Hardening P0 item 5: unsafe mode + permission interception.
  unsafe_active?: boolean;
  permission_interception?: string;
  // Hardening P2 item 35: local storage pressure.
  outbox_bytes?: number;
  artifact_spool_bytes?: number;
  // Hardening P2 item 37: maintenance drain — no NEW assignments.
  drained?: boolean;
  // ADR 0029: how the node delivers its local AGENTGRID_ADAPTER_ENV entries.
  // Counts only (names and values stay on the node). `null`/absent means the
  // node has never reported — which is NOT the same claim as plain === 0.
  adapter_env_delivery?: { plain: number; gateway: number; exchange?: number } | null;
  // ADR 0026 reachability: relays the last heartbeat crossed, as observed by
  // the control plane from the header a relay stamps (0 = none). `null` =
  // no heartbeat since the column existed.
  relay_hops?: number | null;
  // ADR 0012 reachability: the node reports that its egress proxy pool has an
  // entry in rotation, so it is not connected directly. A node claim — the
  // control plane cannot see a forward proxy. `null` = never reported.
  egress_proxy?: boolean | null;
  // This node carries other nodes' traffic, and this is the address they dial
  // (`AGENTGRID_RELAY_LISTEN` + `AGENTGRID_RELAY_ADVERTISE`). A node claim:
  // the control plane cannot verify an address whose point is to be reachable
  // from where it is not. `null` = not a relay, or one with no dialable
  // address — `relay_listen` below tells those two apart.
  relay_url?: string | null;
  // Where this node *listens* for relay traffic (AGENTGRID_RELAY_LISTEN).
  // Present with relay_url null is the one state worth naming out loud: a relay
  // that is running and announcing nothing, which needs
  // AGENTGRID_RELAY_ADVERTISE rather than AGENTGRID_RELAY_LISTEN.
  relay_listen?: string | null;
  // Feature "opencode profiles": the opencode profile this node applies.
  opencode_profile_id?: string | null;
}

export interface RepoRequirements {
  os?: string | null;
  arch?: string | null;
  tools?: { name: string; version_req: string }[];
  memory_mb?: number | null;
  disk_mb?: number | null;
}

export interface RepositoryView {
  id: string;
  name: string;
  git_url: string;
  default_branch: string;
  validation_command: string | null;
  created_at: string;
  requirements?: RepoRequirements | null;
}

export interface ApprovalView {
  id: string;
  task_id: string;
  attempt_id: string;
  session_id?: string | null;
  permission: string;
  status: "pending" | "allowed" | "denied" | "expired" | "cancelled";
  reason?: string | null;
  scope: string;
  created_at: string;
  expires_at: string;
  decided_at?: string | null;
}

export interface SkillTrustView {
  name: string;
  source: string;
  trusted: boolean;
  decided_by?: string | null;
  decided_at?: string | null;
}

export interface NodeEligibility {
  node_id: string;
  status: string;
  eligible: boolean;
  reasons: string[];
}

export interface TaskEligibility {
  task_id: string;
  no_eligible_nodes: string[];
  nodes: NodeEligibility[];
}

export interface TaskEvent {
  attempt_id: string;
  sequence: number;
  type: string;
  payload: any;
  created_at: string;
  // Hardening P0 item 9: global monotonic ingest cursor (0 on old servers).
  ingest_id: number;
}

export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
  }
}

// Audit X-D5: exported so components that need raw status handling (e.g.
// 204 No Content deletes) still route through the central 401 handling
// instead of hand-rolled fetch() calls.
export async function req(
  method: string,
  path: string,
  body?: unknown,
): Promise<Response> {
  const headers: Record<string, string> = {};
  if (body !== undefined) headers["Content-Type"] = "application/json";
  const r = await fetch(path, {
    method,
    headers,
    credentials: "include",
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  if (r.status === 401 && !path.startsWith("/v1/auth/")) {
    // Cookie expired/invalid: drop the in-memory auth flag and reload to login.
    markUnauthed();
    if (typeof window !== "undefined") window.location.reload();
  }
  return r;
}

/**
 * Await a mutation response and throw a typed ApiError on non-OK. Audit
 * follow-up: every view hand-rolled `if (!r.ok) setError(new Error(...))`
 * with drifted messages that lost the status code; callers now just
 * `await reqOk(...)` inside their existing try/catch.
 */
export async function reqOk(r: Response): Promise<Response> {
  if (!r.ok)
    throw new ApiError(
      r.status,
      `${r.url.replace(location.origin, "")} -> ${r.status}`,
    );
  return r;
}

export async function getJson<T>(path: string): Promise<T> {
  const r = await req("GET", path);
  if (!r.ok) throw new ApiError(r.status, `GET ${path} -> ${r.status}`);
  return r.json();
}

export async function postJson<T>(path: string, body: unknown): Promise<T> {
  const r = await req("POST", path, body);
  if (!r.ok) throw new ApiError(r.status, `POST ${path} -> ${r.status}`);
  return r.json();
}

export function login(username: string, password: string) {
  return postJson<{ token: string }>("/v1/auth/login", {
    username,
    password,
  }).then((r) => {
    markAuthed();
    return r;
  });
}

export function setup(username: string, password: string, setupToken: string) {
  return postJson<{ token: string }>("/v1/auth/setup", {
    username,
    password,
    setup_token: setupToken,
  }).then((r) => {
    markAuthed();
    return r;
  });
}

export function logout() {
  // Clear the HttpOnly cookie server-side; the browser cannot read/delete it directly.
  return fetch("/v1/auth/logout", {
    method: "POST",
    credentials: "include",
  }).finally(() => markUnauthed());
}

/** Session probe used once on page load. The JWT stays in the HttpOnly cookie;
 * this only asks the server whether it is still valid. */
export interface WhoAmI {
  username: string;
  role: string;
}

export async function whoami(): Promise<WhoAmI> {
  const r = await req("GET", "/v1/auth/me");
  if (!r.ok) throw new ApiError(r.status, `GET /v1/auth/me -> ${r.status}`);
  return r.json();
}

/**
 * Body of `POST /v1/tasks`, mirroring `CreateTaskRequest` in
 * `crates/common/src/lib.rs` and the `CreateTaskRequest` schema in
 * `docs/openapi.yaml`. Only `prompt`, `repository` and `adapter` are mandatory.
 *
 * Every optional field is `?:` and must be **omitted** rather than sent as
 * `null`: the control plane's serde sees the two as the same `None` for most
 * fields, but `retry_on_node_loss` is a real tri-state — absent/`null` means
 * "retry on node loss" while `false` means "node loss is terminal" — so a
 * `null` there would be indistinguishable from the default and the UI could
 * never turn the retry off.
 */
export interface CreateTaskInput {
  prompt: string;
  repository: string;
  adapter: string;
  /** Specialized agent role (Stage 20). CP resolves prompt/skills/MCP/guard. */
  role_id?: number;
  /** Per-role model fallback chain. */
  fallback_role?: string;
  requested_node_id?: string;
  timeout_secs?: number;
  validation_command?: string;
  base_commit?: string;
  parent_acp_session_id?: string;
  consensus_group_id?: string;
  consensus_member?: string;
  consensus_mode?: "solve" | "review";
  review_of?: string;
  max_tokens?: number;
  max_cost_cents?: number;
  network_mode?: "none" | "restricted" | "unrestricted";
  security_profile?: string;
  group_id?: string;
  agent_id?: string;
  opencode_override?: { model?: string; small_model?: string };
  adapter_env_overrides?: Record<string, string>;
  github_push?: boolean;
  github_repo?: string;
  github_issue?: number;
  github_base_ref?: string;
  github_create?: boolean;
  /** Total attempts; `1` (the default) means no auto-retry. */
  max_attempts?: number;
  /**
   * Whether losing the node may spend the `max_attempts` budget. Omitted or
   * `true` = yes (the default); `false` keeps node loss terminal
   * (`failed` / `node_lost`). A lost attempt is the one failure the control
   * plane has no evidence about — the node died mid-run and never reported
   * what the agent did — so turning this off is the safe choice when the
   * agent may already have pushed a branch or called out to the world. Only
   * meaningful with `max_attempts > 1`; the retry is steered onto a
   * *different* node.
   */
  retry_on_node_loss?: boolean;
}

export function createTask(body: CreateTaskInput) {
  return postJson<TaskView>("/v1/tasks", body);
}

export function getTask(id: string) {
  return getJson<TaskView>(`/v1/tasks/${id}`);
}

interface ListResponse<T> {
  items: T[];
  next_cursor?: string | null;
}

/**
 * GET a list endpoint, auto-paging through the keyset cursor until the
 * server reports no more pages. Audit follow-up: `next_cursor` was declared
 * but never read, so every list silently truncated at the server's default
 * page cap (~100 rows) with no indication. The cursor is the opaque
 * `"created_at,id"` pair the server emits; it round-trips as the
 * `after_created_at` / `after_id` query parts. A bare-array response (old
 * servers) stops paging after one request.
 */
export async function listGet<T>(path: string, limit?: number): Promise<T[]> {
  const out: T[] = [];
  let cursor: string | null = null;
  let first = true;
  while (first || cursor) {
    const params = new URLSearchParams();
    const base = path.includes("?") ? path.slice(0, path.indexOf("?")) : path;
    for (const [k, v] of new URLSearchParams(
      path.includes("?") ? path.slice(path.indexOf("?") + 1) : "",
    )) {
      params.set(k, v);
    }
    if (limit !== undefined && first) params.set("limit", String(limit));
    if (cursor) {
      const idx = cursor.indexOf(",");
      if (idx <= 0) break; // malformed cursor — stop rather than loop
      params.set("after_created_at", cursor.slice(0, idx));
      params.set("after_id", cursor.slice(idx + 1));
    }
    const raw = await getJson<unknown>(`${base}?${params.toString()}`);
    first = false;
    if (Array.isArray(raw)) {
      out.push(...(raw as T[]));
      break;
    }
    const resp = raw as ListResponse<T>;
    if (!resp || !Array.isArray(resp.items)) break;
    out.push(...resp.items);
    cursor = resp.next_cursor ?? null;
  }
  return out;
}

export function listTasks(limit?: number): Promise<TaskView[]> {
  return listGet<TaskView>("/v1/tasks", limit);
}

/** Plan 1.3: FTS5 full-text search over tasks. */
export function searchTasks(q: string): Promise<TaskView[]> {
  return listGet<TaskView>(`/v1/search?q=${encodeURIComponent(q)}`);
}

export interface EventSearchHit {
  task_id: string;
  attempt_id: string;
  sequence: number;
  event_type: string;
  payload: string;
}

export function searchEvents(q: string): Promise<EventSearchHit[]> {
  return listGet<EventSearchHit>(
    `/v1/search/events?q=${encodeURIComponent(q)}`,
  );
}

export function listNodes(): Promise<NodeView[]> {
  return listGet<NodeView>("/v1/nodes");
}

export function listRepos(): Promise<RepositoryView[]> {
  return listGet<RepositoryView>("/v1/repositories");
}

export function getEligibility(id: string) {
  return getJson<TaskEligibility>(`/v1/tasks/${id}/eligibility`);
}

export function getTaskEvents(taskId: string, after?: number, tail?: number) {
  // Hardening P0 item 9: resume on the global ingest cursor (0 = from start).
  // Plan 6.7 (#579): `tail` serves the last N events for fast Task details
  // (applies only without a forward cursor — the server ignores it then).
  const q =
    after && after > 0
      ? `?after_ingest=${after}`
      : tail && tail > 0
        ? `?tail=${tail}`
        : "";
  return getJson<TaskEvent[]>(`/v1/tasks/${taskId}/events${q}`);
}

export function revokeNode(id: string) {
  return req("DELETE", `/v1/nodes/${id}`);
}

// Plan 1.3 (#13): task tags — list / add / remove.
export function listTaskTags(id: string) {
  return getJson<string[]>(`/v1/tasks/${id}/tags`);
}

export function addTaskTag(id: string, tag: string) {
  return req("POST", `/v1/tasks/${id}/tags/${encodeURIComponent(tag)}`);
}

export function removeTaskTag(id: string, tag: string) {
  return req("DELETE", `/v1/tasks/${id}/tags/${encodeURIComponent(tag)}`);
}

// Hardening P2 item 37: drain (stop NEW assignments) / undrain a node.
export function drainNode(id: string, drain: boolean) {
  return req("POST", `/v1/nodes/${id}/drain?drain=${drain}`);
}

export interface WorkflowRun {
  id: string;
  template_id: string;
  status: string;
  created_at: string;
  finished_at: string | null;
  context?: string | null;
  repository?: string | null;
  base_commit?: string | null;
  auto_approve_plan?: boolean | null;
  github_push?: boolean | null;
  github_repo?: string | null;
  github_issue?: number | null;
  github_create?: boolean | null;
  assembly?: boolean | null;
  adapter?: string | null;
}

export interface StepProjection {
  step_id: string;
  role: string;
  status: string;
  depends_on: string[];
  requested_node_id?: string | null;
  task_id?: string | null;
  node_id?: string | null;
  attempts: number;
  verdict: string;
  error_code?: string | null;
  started_at?: string | null;
  finished_at?: string | null;
  has_patch?: boolean;
  publication?: {
    status: "pushed" | "failed" | "unsupported";
    branch: string;
    repository?: string | null;
    sha: string;
  };
  // Plan 3.3: step outcome surfaced without the CLI.
  prompt?: string | null;
  commit_sha?: string | null;
  result?: string | null;
}

export interface BudgetUsage {
  messages: number;
  rounds: number;
  bytes: number;
  tokens: number;
  cost_cents: number;
  wall_seconds: number;
  repeated_handoffs: number;
}

export interface BudgetBreach {
  field: string;
  limit: number;
  observed: number;
}

export interface WorkflowBudget {
  max_messages?: number | null;
  max_rounds?: number | null;
  max_bytes?: number | null;
  max_tokens?: number | null;
  max_cost_cents?: number | null;
  max_wall_seconds?: number | null;
  max_repeated_handoffs?: number | null;
}

export interface BudgetSnapshot {
  limits: WorkflowBudget;
  usage: BudgetUsage;
  breach: BudgetBreach | null;
}

export interface WorkflowProjection {
  run: WorkflowRun;
  steps: StepProjection[];
  budget?: BudgetSnapshot | null;
  pending_plan?: string | null;
}

export function listWorkflowRuns(): Promise<WorkflowRun[]> {
  return listGet<WorkflowRun>("/v1/workflow-runs");
}

export function getWorkflowProjection(id: string) {
  return getJson<WorkflowProjection>(`/v1/workflow-runs/${id}/projection`);
}

export function createAssembly(body: unknown) {
  return postJson<WorkflowRun>("/v1/assembly", body);
}

export function cancelWorkflowRun(id: string) {
  return req("POST", `/v1/workflow-runs/${id}/cancel`, {});
}

export function approveWorkflowPlan(id: string) {
  return req("POST", `/v1/workflow-runs/${id}/approve-plan`, {});
}

export function cancelTask(id: string) {
  return req("POST", `/v1/tasks/${id}/cancel`, {});
}

export function retryTask(id: string) {
  return req("POST", `/v1/tasks/${id}/retry`, {});
}

// Competitor plan 1.1: pending patch-review approval for a task, or null.
export function getTaskReviewApproval(taskId: string) {
  return getJson<ApprovalView | null>(`/v1/tasks/${taskId}/review-approval`);
}

// Competitor-gap feature (diff review): inline annotations on an attempt's
// diff/plan, plus "send for rework" — a fresh task with the annotations
// folded into the prompt.
export interface PatchAnnotation {
  id: string;
  attempt_id: string;
  file: string;
  line_start: number | null;
  line_end: number | null;
  comment: string;
  created_at: string;
}

export interface CreateAnnotationRequest {
  file: string;
  line_start?: number | null;
  line_end?: number | null;
  comment: string;
}

export interface ReworkResponse {
  task_id: string;
}

// Competitor-gap feature (convergence metrics): single-attempt detail.
export interface AttemptView {
  id: string;
  task_id: string;
  number: number;
  status: string;
  validation_rounds?: number;
}

export function showAttempt(attemptId: string): Promise<AttemptView> {
  return getJson<AttemptView>(`/v1/attempts/${attemptId}`);
}

export function listAnnotations(attemptId: string): Promise<PatchAnnotation[]> {
  return getJson<PatchAnnotation[]>(`/v1/attempts/${attemptId}/annotations`);
}

export function addAnnotation(
  attemptId: string,
  body: CreateAnnotationRequest,
): Promise<PatchAnnotation> {
  return postJson<PatchAnnotation>(
    `/v1/attempts/${attemptId}/annotations`,
    body,
  );
}

export function reworkAttempt(attemptId: string): Promise<ReworkResponse> {
  return postJson<ReworkResponse>(`/v1/attempts/${attemptId}/rework`, {});
}

export function listApprovals(status?: string): Promise<ApprovalView[]> {
  return listGet<ApprovalView>(
    status
      ? `/v1/approvals?status=${encodeURIComponent(status)}`
      : "/v1/approvals",
  );
}

// Sidebar badge: count of pending approvals. Pending queues are small in
// practice, but cap the fetch at 50 pages-worth to avoid an unbounded walk
// on a runaway queue; the badge shows "50+" in that case.
export async function countPendingApprovals(): Promise<number | null> {
  try {
    const list = await listGet<ApprovalView>(
      `/v1/approvals?status=pending`,
      200,
    );
    return list.length;
  } catch {
    return null; // don't badge on transient errors
  }
}

export function answerApproval(
  id: string,
  decision: "allow" | "deny",
  reason?: string,
) {
  return req(
    "POST",
    `/v1/approvals/${id}/${decision}`,
    reason ? { reason } : {},
  );
}

export function listSkills(source?: string): Promise<SkillTrustView[]> {
  return listGet<SkillTrustView>(
    source ? `/v1/skills?source=${encodeURIComponent(source)}` : "/v1/skills",
  );
}

export function setSkillTrust(name: string, source: string, trusted: boolean) {
  const dec = trusted ? "trust" : "untrust";
  return req(
    "POST",
    `/v1/skills/${encodeURIComponent(name)}/${dec}?source=${encodeURIComponent(source)}`,
  );
}

// Hardening P2 item 36: artifact download returns { text, sha256 } — the
// server-computed integrity hash is exposed for display.
export interface ArtifactDownload {
  text: string;
  sha256: string | null;
}

export async function getArtifact(
  taskId: string,
  name: string,
): Promise<ArtifactDownload | null> {
  const r = await req("GET", `/v1/tasks/${taskId}/artifacts/${name}`);
  if (r.status === 404) return null;
  if (!r.ok) throw new ApiError(r.status, `GET artifact -> ${r.status}`);
  const text = await r.text();
  return { text, sha256: r.headers.get("x-artifact-sha256") };
}

/// Stream a task's events over SSE with automatic reconnect + resume by
/// sequence, so a dropped connection never loses or duplicates events.
export interface StreamHandle {
  close: () => void;
}

// Audit X-D5b: shared SSE reconnect loop. Both streams used to carry
// near-identical copies of the backoff schedule, the 401→login handling and
// the line-buffered reader pump; they drifted (only one surfaced errors).
// `path` may be a function so task streams can rebuild their resume cursor
// after every reconnect.
function sseConnect(
  path: string | (() => string),
  onLine: (line: string) => void,
  onError?: (err: Error) => void,
): StreamHandle {
  let closed = false;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let backoff = 500;
  let activeReader: { cancel: () => Promise<unknown> } | null = null;

  const schedule = (fn: () => void) => {
    timer = setTimeout(fn, backoff);
    backoff = Math.min(backoff * 2, 5000);
  };

  const run = async () => {
    if (closed) return;
    try {
      const p = typeof path === "function" ? path() : path;
      const r = await fetch(p, { credentials: "include" });
      if (r.status === 401) {
        // Cookie expired: same handling as req() — back to login, no retry loop.
        markUnauthed();
        if (typeof window !== "undefined") window.location.reload();
        return;
      }
      if (!r.ok || !r.body)
        throw new ApiError(r.status, `stream -> ${r.status}`);
      backoff = 500;
      const reader = r.body.getReader();
      activeReader = reader;
      const decoder = new TextDecoder();
      let buf = "";
      while (!closed) {
        const { done, value } = await reader.read();
        if (done) break;
        buf += decoder.decode(value, { stream: true });
        let idx: number;
        while ((idx = buf.indexOf("\n")) >= 0) {
          const line = buf.slice(0, idx).trim();
          buf = buf.slice(idx + 1);
          onLine(line);
        }
      }
    } catch (err) {
      if (closed) return;
      onError?.(err as Error);
      if (!closed) schedule(run);
      return;
    }
    // Stream closed by server: resume from the caller's cursor to stay live.
    if (!closed) schedule(run);
  };

  run();
  return {
    close() {
      closed = true;
      if (timer) clearTimeout(timer);
      // Cancel the in-flight read so the pending reader.read() resolves
      // immediately — otherwise the socket stayed open until the next
      // server keep-alive (up to ~15 s) after route switches.
      activeReader?.cancel().catch(() => {});
    },
  };
}

export function streamTask(
  taskId: string,
  opts: {
    after?: number;
    onEvent: (e: TaskEvent) => void;
    onError?: (err: Error) => void;
  },
): StreamHandle {
  let lastIngest = opts.after ?? 0;
  // Hardening P0 item 9: resume on the global ingest cursor so a retry never
  // reorders or re-delivers events across attempts.
  return sseConnect(
    () => `/v1/tasks/${taskId}/events/stream?after_ingest=${lastIngest}`,
    (line) => {
      if (!line.startsWith("data:")) return;
      const data = line.slice(5).trim();
      if (!data) return;
      try {
        const e = JSON.parse(data) as TaskEvent;
        if (e.ingest_id > lastIngest) lastIngest = e.ingest_id;
        opts.onEvent(e);
      } catch {
        /* ignore malformed */
      }
    },
    opts.onError,
  );
}

// Plan 3.4: audit trail (who decided what) with an action filter.
export interface AuditEvent {
  id: string;
  actor_type: string;
  actor_id: string | null;
  action: string;
  subject: string | null;
  payload: string | null;
  created_at: string;
}

export function listAudit(action?: string, limit = 100): Promise<AuditEvent[]> {
  const q = new URLSearchParams();
  if (action) q.set("action", action);
  q.set("limit", String(limit));
  return listGet<AuditEvent>(`/v1/audit?${q.toString()}`);
}

// Server-side audit pagination: one page at a time, paging BACK in time with
// the `before_*` keyset cursor the /v1/audit handler emits. (listGet's
// forward `after_*` auto-pager does not apply to newest-first trails.)
export interface AuditPage {
  items: AuditEvent[];
  next_cursor: string | null;
}

export async function listAuditPage(
  action: string | undefined,
  beforeCursor: string | null,
  limit = 100,
): Promise<AuditPage> {
  const q = new URLSearchParams();
  if (action) q.set('action', action);
  q.set('limit', String(limit));
  if (beforeCursor) {
    const idx = beforeCursor.indexOf(',');
    if (idx > 0) {
      q.set('before_created_at', beforeCursor.slice(0, idx));
      q.set('before_id', beforeCursor.slice(idx + 1));
    }
  }
  const raw = await getJson<unknown>(`/v1/audit?${q.toString()}`);
  if (Array.isArray(raw)) {
    // Old server without the cursor envelope: single page, no continuation.
    return { items: raw as AuditEvent[], next_cursor: null };
  }
  const resp = raw as ListResponse<AuditEvent>;
  return {
    items: Array.isArray(resp?.items) ? resp.items : [],
    next_cursor: resp?.next_cursor ?? null,
  };
}

// Plan 3.2: change-notification stream. The server emits `hello` on connect
// and `change` whenever the task/node/workflow-run status fingerprint moves;
// lists refetch only on those events, so an idle UI makes zero requests.
export function streamChanges(onChange: () => void): StreamHandle {
  return sseConnect("/v1/stream", (line) => {
    // hello/change frames both mean "lists may have moved".
    if (line.startsWith("event:") && /hello|change/.test(line)) onChange();
  });
}

// Feature "opencode profiles": control-plane-managed opencode config.
export interface OpencodeProfile {
  id: string;
  name: string;
  hash: string;
  config: Record<string, unknown>;
  /** Previous revision (profile revisions feature). */
  prev?: { hash: string; config: Record<string, unknown> } | null;
  expires_at?: string | null;
  apply_count?: number | null;
  pinned_skills?: string[] | null;
  created_at: string;
  updated_at: string;
}

export interface OpencodeAuditEntry {
  id: string;
  node_id: string;
  profile_id: string | null;
  hash: string;
  trigger: string;
  at: string;
}

export function listOpencodeProfiles(): Promise<OpencodeProfile[]> {
  return listGet<OpencodeProfile>("/v1/opencode-profiles");
}

export function getOpencodeAudit(
  nodeId: string,
): Promise<OpencodeAuditEntry[]> {
  return listGet<OpencodeAuditEntry>(`/v1/nodes/${nodeId}/opencode-audit`);
}

// ---- Users (plan 5.2) ----

export interface UserEntry {
  username: string;
  role: string;
}

export function listUsers(): Promise<UserEntry[]> {
  return getJson("/v1/users");
}

export function createUser(username: string, password: string, role: string) {
  return postJson("/v1/users", { username, password, role });
}

// ---- Learnings (plan 1.12 / Stage 7) ----

export interface RepoLearning {
  id: string;
  repository: string;
  statement: string;
  confidence: number;
  source_attempt_id: string | null;
  approved: boolean;
  created_at: string;
  updated_at: string;
}

export function listLearnings(
  repo: string,
  approved?: boolean,
): Promise<RepoLearning[]> {
  const q = approved === undefined ? "" : `?approved=${approved}`;
  return getJson(`/v1/repos/${encodeURIComponent(repo)}/learnings${q}`);
}

export function addLearning(
  repo: string,
  statement: string,
  sourceAttemptId?: string,
) {
  return postJson(`/v1/repos/${encodeURIComponent(repo)}/learnings`, {
    repository: repo,
    statement,
    confidence: 0.5,
    source_attempt_id: sourceAttemptId ?? null,
  });
}

export function setLearningApproved(id: string, approved: boolean) {
  return postJson(`/v1/learnings/${id}/approve`, { approved });
}

export function deleteLearning(id: string) {
  return req("DELETE", `/v1/learnings/${id}`);
}

// ---- Agents (plan 2.1 #18) ----

export interface Agent {
  id: string;
  name: string;
  role: string;
  prompt: string;
  skills: string[];
  budget_usd: number;
  max_tasks: number | null;
  heartbeat_interval_secs: number | null;
  last_heartbeat_at: string | null;
  created_at: string;
  tasks_spent: number;
}

export interface AgentAction {
  id: string;
  agent_id: string;
  action: string;
  detail: string;
  created_at: string;
}

export function listAgents(): Promise<Agent[]> {
  return getJson("/v1/agents");
}

export function createAgent(body: {
  name: string;
  role?: string;
  prompt?: string;
  skills?: string[];
  budget_usd?: number;
  max_tasks?: number | null;
}) {
  return postJson("/v1/agents", body);
}

export function listAgentActions(agentId: string): Promise<AgentAction[]> {
  return listGet(`/v1/agents/${agentId}/actions`);
}

// ---- Specialized agent roles (Stage 20) ----

export interface AgentRole {
  id: number;
  name: string;
  system_prompt: string;
  adapter: string;
  model_id: number | null;
  pinned_skills: string[];
  mcp_server_ids: string[];
  guard_allow: string;
  guard_deny: string;
  network_mode: string;
  read_only: boolean;
  enabled: boolean;
}

export interface AgentRolePatch {
  name?: string;
  system_prompt?: string;
  adapter?: string;
  model_id?: number | null;
  pinned_skills?: string[];
  mcp_server_ids?: string[];
  guard_allow?: string;
  guard_deny?: string;
  network_mode?: string;
  read_only?: boolean;
  enabled?: boolean;
}

export function listAgentRoles(): Promise<AgentRole[]> {
  return getJson("/v1/agent-roles");
}

export function createAgentRole(body: {
  name: string;
  system_prompt: string;
  adapter?: string;
  model_id?: number | null;
  pinned_skills?: string[];
  mcp_server_ids?: string[];
  guard_allow?: string;
  guard_deny?: string;
  network_mode?: string;
  read_only?: boolean;
}): Promise<AgentRole> {
  return postJson("/v1/agent-roles", body);
}

export async function updateAgentRole(
  id: number,
  patch: AgentRolePatch,
): Promise<AgentRole> {
  const r = await req("PATCH", `/v1/agent-roles/${id}`, patch);
  await reqOk(r);
  return r.json();
}

export async function deleteAgentRole(id: number): Promise<void> {
  await reqOk(await req("DELETE", `/v1/agent-roles/${id}`));
}

// ---- Conversations (multi-turn chat over tasks) ----

export interface Conversation {
  id: string;
  adapter: string;
  repository: string;
  created_at: string;
}

export interface ConversationMessage {
  seq: number;
  role: string;
  content: string;
  task_id: string | null;
  created_at: string;
}

export function listConversations(): Promise<Conversation[]> {
  return listGet("/v1/conversations");
}

export async function deleteConversation(id: string): Promise<void> {
  await reqOk(await req("DELETE", `/v1/conversations/${encodeURIComponent(id)}`));
}

export function getChatConversation(chatId: number): Promise<{
  chat_id: number;
  conversation_id: string | null;
}> {
  return getJson(`/v1/conversations/chat/${chatId}`);
}

export function getProjectPrompt(repository: string): Promise<{
  repository: string;
  system_prompt: string;
}> {
  return getJson(`/v1/projects/${encodeURIComponent(repository)}/prompt`);
}

export async function saveProjectPrompt(
  repository: string,
  systemPrompt: string,
): Promise<void> {
  const r = await req(
    "PUT",
    `/v1/projects/${encodeURIComponent(repository)}/prompt`,
    { system_prompt: systemPrompt },
  );
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
}

export function getProjectEnv(repository: string): Promise<{
  repository: string;
  env: Record<string, string>;
}> {
  return getJson(`/v1/projects/${encodeURIComponent(repository)}/env`);
}

export async function saveProjectEnv(
  repository: string,
  env: Record<string, string>,
): Promise<void> {
  const r = await req(
    "PUT",
    `/v1/projects/${encodeURIComponent(repository)}/env`,
    env,
  );
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
}

export async function deleteProjectEnv(repository: string): Promise<void> {
  await reqOk(
    await req("DELETE", `/v1/projects/${encodeURIComponent(repository)}/env`),
  );
}

export function createConversation(adapter: string, repository?: string) {
  return postJson("/v1/conversations", {
    adapter,
    repository: repository ?? "",
  });
}

export function getConversation(id: string) {
  return getJson<Conversation>(`/v1/conversations/${id}`);
}

export function listConversationMessages(
  id: string,
): Promise<ConversationMessage[]> {
  return listGet(`/v1/conversations/${id}/messages`);
}

export function appendConversationMessage(id: string, content: string) {
  return postJson(`/v1/conversations/${id}/messages`, { content });
}

// ---- Shared context (plan 1.12 #7: task-group /v1/task-groups/:id/context) ----

export interface SharedContextEntry {
  key: string;
  value: string;
  updated_at: string;
}

export function listSharedContext(
  groupId: string,
): Promise<SharedContextEntry[]> {
  return getJson(`/v1/task-groups/${groupId}/context`);
}

export function setSharedContext(groupId: string, key: string, value: string) {
  // PUT, not POST — matches the route declaration on the control plane.
  return req('PUT', `/v1/task-groups/${groupId}/context/${encodeURIComponent(key)}`, {
    value,
  });
}

export function deleteSharedContext(groupId: string, key: string) {
  return req(
    "DELETE",
    `/v1/task-groups/${groupId}/context/${encodeURIComponent(key)}`,
  );
}

// ---- MCP servers (Stage 13 registry) ----

export interface McpServer {
  id: string;
  name: string;
  command: string;
  args: string[];
  env_requirements: string[];
  enabled: boolean;
}

export function listMcpServers(): Promise<McpServer[]> {
  return getJson("/v1/mcp-servers");
}

export function createMcpServer(body: {
  id: string;
  name: string;
  command: string;
  args?: string[];
  env_requirements?: string[];
  enabled?: boolean;
}) {
  return postJson("/v1/mcp-servers", body);
}

export function deleteMcpServer(id: string) {
  return req("DELETE", `/v1/mcp-servers/${id}`);
}

// ---- Agent profiles (Stage 13: revisions over system_prompt/autonomy) ----

export interface AgentProfileRevision {
  id: string;
  revision: number;
  system_prompt: string;
  autonomy: string;
  memory_max: number | null;
  cpu_quota: number | null;
  tasks_max: number | null;
  created_at: string;
  created_by: string | null;
  active: boolean;
  secret_requirements: { env: string; required: boolean }[];
  adapter_version: string | null;
  mcp_server_ids: string[];
}

export function listAgentProfiles(): Promise<string[]> {
  return getJson("/v1/profiles");
}

export function listProfileRevisions(
  id: string,
): Promise<AgentProfileRevision[]> {
  return getJson(`/v1/profiles/${id}`);
}

export function createProfileRevision(
  id: string,
  body: {
    system_prompt?: string;
    autonomy?: string;
    memory_max?: number | null;
    cpu_quota?: number | null;
    tasks_max?: number | null;
    secret_requirements?: { env: string; required: boolean }[];
    adapter_version?: string | null;
    mcp_server_ids?: string[];
  },
) {
  return postJson(`/v1/profiles/${id}`, body);
}

export function activateProfileRevision(id: string, revision: number) {
  return postJson(`/v1/profiles/${id}/activate`, { revision });
}

// ---- Admin ----

export function adminBackup(path: string) {
  return postJson("/v1/admin/backup", { path });
}

export interface StorageGcResult {
  dry_run: boolean;
  orphan_files: number;
  orphan_bytes: number;
  metadata_without_file: number;
  free_mb: number;
}

export function storageGc(dryRun: boolean) {
  return postJson<StorageGcResult>("/v1/admin/storage-gc", { dry_run: dryRun });
}

// ---- Repositories (registry) ----

export function createRepository(body: {
  name: string;
  git_url: string;
  default_branch: string;
  validation_command?: string;
}): Promise<RepositoryView> {
  return postJson("/v1/repositories", body);
}

export async function deleteRepository(id: string): Promise<void> {
  const r = await req("DELETE", `/v1/repositories/${encodeURIComponent(id)}`);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
}

export async function updateRepository(
  id: string,
  patch: {
    name?: string;
    git_url?: string;
    default_branch?: string;
    validation_command?: string | null;
  },
): Promise<RepositoryView> {
  const r = await req("PATCH", `/v1/repositories/${encodeURIComponent(id)}`, patch);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

// ---- Egress proxies (CP-managed pool, ADR 0012) ----

export interface ProxyView {
  id: number;
  url: string;
  node_id: string | null;
  created_at: string;
}

export async function listProxies(): Promise<ProxyView[]> {
  const v = await getJson<{ items: ProxyView[] }>("/v1/proxies");
  return v.items;
}

export function addProxy(url: string, nodeId: string | null) {
  return postJson("/v1/proxies", { url, node_id: nodeId });
}

export function removeProxy(id: number) {
  return req("DELETE", `/v1/proxies/${id}`);
}

// --- Node provisioning from the panel (POST /v1/node-installs) -------------
//
// The control plane can only do this when it was started with
// AGENTGRID_PROVISION_ENABLED=1; `reason` is the operator-facing explanation
// the modal renders instead of a form, so it is part of the contract.

export interface ProvisioningInfo {
  enabled: boolean;
  node_binary: string | null;
  reason: string | null;
}

export type InstallState = "issued" | "running" | "succeeded" | "failed";

/**
 * One CP peer, as the replica answering `/v1/cluster/status` sees it.
 *
 * `state` is derived from exchanges the consensus protocol already makes, not
 * from a separate probe: `up` = the last attempt succeeded, `stale` = one miss
 * or no contact for two election timeouts, `down` = repeated failures, `never`
 * = no exchange yet. On a standby most peers read `never` — only the leader
 * fans out to everyone.
 */
export interface ClusterPeer {
  id: string;
  url: string;
  role: string;
  last_ok_unix: number | null;
  age_secs: number | null;
  state: "up" | "stale" | "down" | "never";
  applied_seq: number | null;
  consecutive_failures: number;
}

export interface ClusterStatus {
  node_id: string;
  cluster_id: string;
  role: string;
  term: number;
  epoch: number;
  leader_id: string | null;
  leader_url: string | null;
  applied_seq: number;
  peers: ClusterPeer[];
}

export async function getClusterStatus(): Promise<ClusterStatus> {
  return getJson<ClusterStatus>("/v1/cluster/status");
}

export interface InstallJob {
  id: string;
  host: string;
  name: string;
  state: InstallState;
  steps: string[];
  error: string | null;
  server_url: string | null;
  started_at: string;
  finished_at: string | null;
}

export interface InstallNodeRequest {
  host: string;
  name?: string;
  adapters?: string;
  repositories?: string;
  max_concurrency?: number;
  server?: string;
  data_dir?: string;
  ssh_key?: string;
  /** OpenSSH certificate for `ssh_key`: CA-signed, short-lived, never copied. */
  ssh_cert?: string;
  password?: string;
  accept_new_host_key?: boolean;
  host_key_fingerprint?: string;
  allow_root?: boolean;
}

export function getProvisioning(): Promise<ProvisioningInfo> {
  return getJson<ProvisioningInfo>("/v1/provisioning");
}

/**
 * Start an install. The server answers with a job id; `getInstallJob` follows
 * it. A non-OK response carries `{ error }` with the reason to show — the
 * generic `postJson` message ("POST /v1/node-installs -> 403") is useless to
 * an operator, so read the body out of the failed response here.
 */
export async function startNodeInstall(
  body: InstallNodeRequest,
): Promise<{ job_id: string; state: InstallState }> {
  const r = await req("POST", "/v1/node-installs", body);
  if (!r.ok) {
    let msg = `POST /v1/node-installs -> ${r.status}`;
    try {
      const j = await r.json();
      if (j && typeof j.error === "string") msg = j.error;
    } catch {
      // Non-JSON error body: keep the status message.
    }
    throw new ApiError(r.status, msg);
  }
  return r.json();
}

export function getInstallJob(id: string): Promise<InstallJob> {
  return getJson<InstallJob>(`/v1/node-installs/${id}`);
}

export function listInstallJobs(): Promise<InstallJob[]> {
  return getJson<InstallJob[]>("/v1/node-installs");
}

/**
 * Delete one install record — the trace of a host that was configured and will
 * never arrive. These rows are kept indefinitely on purpose (they answer "was
 * this host ever configured?"), so removing one is an explicit act. 409 means
 * the install is running right now and must not be deleted out from under it.
 */
export async function forgetInstallJob(id: string): Promise<void> {
  const r = await req("DELETE", `/v1/node-installs/${encodeURIComponent(id)}`);
  // Reachable despite the disabled button: the row was `issued` when the table
  // rendered and the install started before the click. "DELETE … -> 409" would
  // tell an operator nothing.
  if (r.status === 409)
    throw new ApiError(409, "this install is running right now — let it finish, then forget it");
  await reqOk(r);
}

export interface EnrollTokenView {
  token: string;
  expires_at: string;
}

/**
 * Mint a single-use enrollment token (10 minutes) for the pull-based join.
 *
 * The join command carries the token in clear text — that is what a
 * copy-pasteable command is — so it is deliberately short-lived and can be
 * spent once. Nothing is stored on this side.
 */
export async function createEnrollmentToken(): Promise<EnrollTokenView> {
  const r = await req("POST", "/v1/nodes/enrollment-token");
  if (!r.ok)
    throw new ApiError(
      r.status,
      `POST /v1/nodes/enrollment-token -> ${r.status}`,
    );
  return r.json();
}

/** The relay a join command was built through. */
export interface JoinVia {
  node_id: string;
  name: string;
  relay_url: string;
  // The relay's status when the command was built. `revoked` never reaches the
  // client (the control plane refuses it); `offline` does, and is worth showing
  // — the command is minted for a host nobody can log into.
  status: string;
  last_heartbeat_at: string;
}

/**
 * A ready-to-paste join line, built by the control plane.
 *
 * Built server-side rather than assembled here because only the control plane
 * knows which nodes announced a relay address — `via` is resolved against the
 * fleet, and the command's `--server` is that address.
 */
export interface JoinCommandView {
  token: string;
  expires_at: string;
  command: string;
  server: string;
  via?: JoinVia | null;
}

export interface JoinCommandRequest {
  name: string;
  host?: string;
  via?: string;
  // Put `--probe` in the line: the host checks what it can reach before
  // installing anything, and stops if the check fails. The only cheap way to
  // find out that a relay does not actually forward.
  probe?: boolean;
}

/**
 * Mint a token and build the join line in one step.
 *
 * `via` names a node whose relay carries the join, for a host that cannot
 * reach this control plane. A node that announces no relay address is a 409,
 * not a silent fallback to a direct join: the operator asked for a relay
 * *because* the host cannot reach us, so a direct command is a command that
 * fails where they cannot look.
 */
export async function joinCommand(r: JoinCommandRequest): Promise<JoinCommandView> {
  const res = await req("POST", "/v1/nodes/join-command", r);
  if (!res.ok) {
    const detail = await res.text().catch(() => "");
    throw new ApiError(
      res.status,
      detail.trim() || `POST /v1/nodes/join-command -> ${res.status}`,
    );
  }
  return res.json();
}

/** CP-managed adapter env entry. Values are sealed; the list only exposes a
 * fingerprint, never the secret itself. */
export interface AdapterEnvView {
  id: number;
  adapter: string;
  key: string;
  fingerprint: string;
  value_len: number;
  node_id: string | null;
  created_at: string;
  sealed_for: string[];
  pending: string[];
}

export interface AdapterEnvSet {
  adapter: string;
  key: string;
  value: string;
  node_id?: string | null;
}

export async function listAdapterEnv(): Promise<AdapterEnvView[]> {
  const r = await req("GET", "/v1/adapter-env");
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return (await r.json()).items ?? [];
}

export async function setAdapterEnv(body: AdapterEnvSet): Promise<unknown> {
  const r = await req("PUT", "/v1/adapter-env", body);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export async function deleteAdapterEnv(id: number): Promise<void> {
  const r = await req("DELETE", `/v1/adapter-env/${id}`);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
}

export interface MigrationHost {
  host: string;
  name: string;
  node_id: string | null;
  node_status: string | null;
  /** `node_install` or `env` (AG_REMOTE_* from the control plane's .env). */
  source: string;
}

export interface MigrationJob {
  id: string;
  host: string;
  name: string;
  mode: string;
  server_url: string;
  state: "running" | "succeeded" | "failed";
  steps: string[];
  error: string | null;
  started_at: string;
  finished_at: string | null;
}

export interface MigrationRequest {
  host: string;
  node_id?: string | null;
  mode: "compose" | "systemd";
  server_url: string;
  ssh_key?: string | null;
  ssh_password?: string | null;
  accept_new_host_key?: boolean;
  host_key_fingerprint?: string | null;
  stop_old: "systemd" | "compose" | "none";
}

export async function listMigrationHosts(): Promise<MigrationHost[]> {
  const r = await req("GET", "/v1/control-plane/migration/hosts");
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return (await r.json()).hosts ?? [];
}

export async function listMigrations(): Promise<MigrationJob[]> {
  const r = await req("GET", "/v1/control-plane/migration");
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return (await r.json()).jobs ?? [];
}

export async function startMigration(body: MigrationRequest): Promise<MigrationJob> {
  const r = await req("POST", "/v1/control-plane/migration", body);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

/** Telegram gateway settings. The token is write-only: after saving, the UI
 * only learns whether one is set and its last four characters. */
export interface TelegramIntegrationView {
  enabled: boolean;
  bot_token_set: boolean;
  bot_token_tail: string;
  api_base: string | null;
  admin_chat_ids: number[];
  autostart: boolean;
  updated_at: string;
}

export interface TelegramIntegrationUpdate {
  enabled?: boolean;
  bot_token?: string;
  api_base?: string;
  admin_chat_ids?: number[];
  autostart?: boolean;
}

export interface GatewayStatus {
  running: boolean;
  pid: number | null;
  started_at: string | null;
  bin: string;
  log: string;
  server: string;
  last_exit: string | null;
}

export function getGatewayStatus(): Promise<GatewayStatus> {
  return getJson<GatewayStatus>("/v1/integrations/telegram/status");
}

export async function startGateway(): Promise<GatewayStatus> {
  const r = await req("POST", "/v1/integrations/telegram/start");
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export async function stopGateway(): Promise<GatewayStatus> {
  const r = await req("POST", "/v1/integrations/telegram/stop");
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export async function getGatewayLogs(lines = 100): Promise<string> {
  const r = await req("GET", `/v1/integrations/telegram/logs?lines=${lines}`);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return (await r.json()).lines ?? "";
}

/** Two-tier (paid/free) model catalog. Tokens are write-only: after saving,
 * the UI only sees token_set and a four-character tail. */
export interface CatalogEntryView {
  id: number;
  tier: "paid" | "free";
  provider: string;
  base_url: string;
  token_set: boolean;
  token_tail: string;
  model: string;
  label: string;
  enabled: boolean;
  status: "active" | "retired" | string;
  retired_reason: string | null;
  retired_at: string | null;
  last_checked_at: string | null;
  last_check_error: string | null;
  probe_failures: number;
  probe_status: "untested" | "ok" | "error" | string;
  probe_error: string | null;
  probe_latency_ms: number | null;
  probed_at: string | null;
  created_at: string;
  updated_at: string;
}

export interface CatalogSelection {
  front_id: number | null;
  brain_id: number | null;
  worker_id: number | null;
}

export interface ModelCatalogView {
  items: CatalogEntryView[];
  selection: CatalogSelection;
}

export interface CatalogEntryInput {
  tier: string;
  provider: string;
  base_url?: string;
  token?: string;
  model: string;
  label?: string;
  enabled?: boolean;
}

export function listModelCatalog(): Promise<ModelCatalogView> {
  return getJson<ModelCatalogView>("/v1/model-catalog");
}

export async function saveCatalogEntry(
  body: CatalogEntryInput,
  id?: number,
): Promise<CatalogEntryView> {
  const r = await req(
    id === undefined ? "POST" : "PUT",
    id === undefined ? "/v1/model-catalog" : `/v1/model-catalog/${id}`,
    body,
  );
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export async function deleteCatalogEntry(id: number): Promise<void> {
  const r = await req("DELETE", `/v1/model-catalog/${id}`);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
}

export function listModelFallbacks(): Promise<{
  roles: Record<string, number[]>;
}> {
  return getJson("/v1/model-catalog/fallbacks");
}

export async function saveModelFallbacks(
  role: string,
  modelIds: number[],
): Promise<void> {
  const r = await req("PUT", `/v1/model-catalog/fallbacks/${encodeURIComponent(role)}`, {
    model_ids: modelIds,
  });
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
}

export async function deleteModelFallbacks(role: string): Promise<void> {
  const r = await req(
    "DELETE",
    `/v1/model-catalog/fallbacks/${encodeURIComponent(role)}`,
  );
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
}

export async function selectCatalogModels(
  selection: CatalogSelection,
): Promise<CatalogSelection> {
  const r = await req("PUT", "/v1/model-catalog/selection", selection);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export interface CatalogCheckSummary {
  checked: number;
  available: number;
  retired: number;
  discovered: number;
  failed: number;
  probed: number;
  probe_ok: number;
  probe_failed: number;
}

export interface CheckSettings {
  assembly_step_limit: number;
  route_retry_limit: number;
  check_free: boolean;
  check_paid: boolean;
  probe_daily: boolean;
}

export function getCheckSettings(): Promise<CheckSettings> {
  return getJson<CheckSettings>("/v1/model-catalog/check/settings");
}

export async function updateCheckSettings(
  patch: Partial<CheckSettings>,
): Promise<CheckSettings> {
  const r = await req("PUT", "/v1/model-catalog/check/settings", patch);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export async function probeModels(ids?: number[]): Promise<ProbeSummary> {
  const r = await req("POST", "/v1/model-catalog/probe", ids ? { ids } : {});
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export interface ProbeSummary {
  probed: number;
  ok: number;
  failed: number;
}

export interface DiscoveredModelView {
  id: number;
  provider: string;
  model_id: string;
  base_url: string;
  token_set: boolean;
  token_tail: string;
  first_seen_at: string;
  last_seen_at: string;
}

export interface CatalogCheckStatus {
  last_run: CatalogCheckSummary & {
    started_at: string;
    finished_at: string | null;
  } | null;
  discovered_total: number;
  discovered: DiscoveredModelView[];
}

export async function runCatalogCheck(): Promise<CatalogCheckSummary> {
  const r = await req("POST", "/v1/model-catalog/check");
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export function getCatalogCheckStatus(): Promise<CatalogCheckStatus> {
  return getJson<CatalogCheckStatus>("/v1/model-catalog/check/status");
}

/** Health of a concrete adapter/provider/model route in real agent runs. */
export interface RouteErrorView {
  id: number;
  route_id: number;
  kind: string;
  error: string;
  occurred_at: string;
}

export interface RouteHealthView {
  id: number;
  adapter: string;
  provider: string;
  model: string;
  base_url: string;
  adapter_probe_status: "untested" | "ok" | "error" | string;
  last_error: string | null;
  failures: number;
  last_ok_at: string | null;
  last_error_at: string | null;
  blocked_until: string | null;
  cooldown_secs: number;
  probe_latency_ms: number | null;
  probed_at: string | null;
  updated_at: string;
  errors: RouteErrorView[];
}

export function listRouteHealth(): Promise<{ routes: RouteHealthView[] }> {
  return getJson<{ routes: RouteHealthView[] }>("/v1/model-catalog/route-health");
}

export async function recheckRoute(id: number): Promise<void> {
  const r = await req("POST", `/v1/model-catalog/route-health/${id}/recheck`);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
}

export async function setRouteCooldown(id: number, secs: number): Promise<void> {
  const r = await req("POST", `/v1/model-catalog/route-health/${id}/cooldown`, { secs });
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
}

export async function addDiscoveredModel(id: number): Promise<CatalogEntryView> {
  const r = await req("POST", `/v1/model-catalog/discovered/${id}/add`);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export async function dismissDiscoveredModel(id: number): Promise<void> {
  const r = await req("DELETE", `/v1/model-catalog/discovered/${id}`);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
}

export interface SttModel {
  id: number;
  name: string;
  hf_id: string;
  engine: string;
  label: string;
  size_hint: string;
  enabled: boolean;
}

export interface SttCatalog {
  items: SttModel[];
  selection: { model_id: number | null; node_id: string };
}

export function listSttModels(): Promise<SttCatalog> {
  return getJson<SttCatalog>("/v1/stt/models");
}

export async function addSttModel(body: {
  name: string;
  hf_id: string;
  engine?: string;
  label?: string;
  size_hint?: string;
}): Promise<SttModel> {
  const r = await req("POST", "/v1/stt/models", body);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export async function removeSttModel(id: number): Promise<void> {
  const r = await req("DELETE", `/v1/stt/models/${id}`);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
}

export async function selectSttModel(modelId: number): Promise<void> {
  const r = await req("PUT", "/v1/stt/selection", {
    model_id: modelId,
    node_id: "",
  });
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
}

export async function setupSttModel(): Promise<{ job_id: string; model: string }> {
  const r = await req("POST", "/v1/stt/setup");
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export interface AdapterSetupResult {
  job_id: string;
  targets: number;
  ws_sent: number;
  model: string;
  install: boolean;
}

export async function setupAdapters(
  install: boolean,
  nodeId?: string,
  adapters?: string[],
): Promise<AdapterSetupResult> {
  const r = await req("POST", "/v1/adapters/setup", {
    install,
    ...(adapters && adapters.length ? { adapters } : {}),
    ...(nodeId ? { node_id: nodeId } : {}),
  });
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export interface ProjectSelection {
  repository: string;
}

export function getProjectSelection(): Promise<ProjectSelection> {
  return getJson<ProjectSelection>("/v1/projects/selection");
}

export async function setProjectSelection(repository: string): Promise<ProjectSelection> {
  const r = await req("PUT", "/v1/projects/selection", { repository });
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export async function createProject(name: string): Promise<RepositoryView> {
  const r = await req("POST", "/v1/projects/new", { name });
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export interface RoleModel {
  id: number;
  tier: string;
  provider: string;
  model: string;
  base_url: string;
  label: string;
}

export function getRoleModel(role: "front" | "brain" | "worker"): Promise<RoleModel> {
  return getJson<RoleModel>(`/v1/model-catalog/role/${role}`);
}

export async function reactivateCatalogEntry(id: number): Promise<CatalogEntryView> {
  const r = await req("POST", `/v1/model-catalog/${id}/reactivate`);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export async function getTelegramIntegration(): Promise<TelegramIntegrationView> {
  return getJson<TelegramIntegrationView>("/v1/integrations/telegram");
}

export async function updateTelegramIntegration(
  body: TelegramIntegrationUpdate,
): Promise<TelegramIntegrationView> {
  const r = await req("PUT", "/v1/integrations/telegram", body);
  if (!r.ok) throw new ApiError(r.status, await r.text().catch(() => ""));
  return r.json();
}

export type PushMode = "default" | "branch" | "off";

export async function projectPushMode(repo: string, mode?: PushMode): Promise<PushMode> {
  const path = `/v1/projects/${encodeURIComponent(repo)}/push-mode`;
  const response = await reqOk(await req(mode === undefined ? "GET" : "PUT", path, mode));
  const value: unknown = await response.json();
  if (value !== "default" && value !== "branch" && value !== "off") {
    throw new Error("Unknown project push mode. Reload the page to try again.");
  }
  return value;
}

export interface PushSettings {
  mode: PushMode;
  approval: "automatic" | "verifier" | "manual";
}

export async function projectPushSettings(repo: string, settings?: PushSettings): Promise<PushSettings> {
  const path = `/v1/projects/${encodeURIComponent(repo)}/push-settings`;
  const response = await reqOk(await req(settings === undefined ? "GET" : "PUT", path, settings));
  const value = await response.json();
  if (!["default", "branch", "off"].includes(value?.mode) ||
      !["automatic", "verifier", "manual"].includes(value?.approval)) {
    throw new Error("Unknown project publication settings.");
  }
  return value;
}

export interface ProjectPlans {
  revision: string;
  manual: string[];
  scan: { paths: string[]; missing: string[]; truncated: boolean } | null;
}

export async function projectPlans(repo: string, update?: Pick<ProjectPlans, "revision" | "manual">): Promise<ProjectPlans> {
  const path = `/v1/projects/${encodeURIComponent(repo)}/plans`;
  const response = await reqOk(await req(update ? "PUT" : "GET", path,
    update && { revision: update.revision, manual: update.manual, scan: null }));
  return response.json();
}
