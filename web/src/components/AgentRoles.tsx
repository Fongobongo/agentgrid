import { useEffect, useState } from "react";
import {
  AgentRole,
  AgentRolePatch,
  createAgentRole,
  deleteAgentRole,
  listAgentRoles,
  updateAgentRole,
} from "../api";
import { ErrorBox, Loading } from "./util";

const csv = (s: string) =>
  s
    .split(",")
    .map((x) => x.trim())
    .filter(Boolean);

const join = (xs: string[]) => xs.join(", ");

export default function AgentRoles() {
  const [roles, setRoles] = useState<AgentRole[] | null>(null);
  const [error, setError] = useState<Error | null>(null);
  const [selected, setSelected] = useState<number | null>(null);
  const [draft, setDraft] = useState<AgentRolePatch>({});
  const [newName, setNewName] = useState("");
  const [newPrompt, setNewPrompt] = useState("");
  const [busy, setBusy] = useState(false);

  const refresh = () => listAgentRoles().then(setRoles).catch(setError);
  useEffect(() => {
    refresh();
  }, []);

  useEffect(() => {
    const r = roles?.find((x) => x.id === selected);
    if (r)
      setDraft({
        name: r.name,
        system_prompt: r.system_prompt,
        adapter: r.adapter,
        model_id: r.model_id,
        pinned_skills: r.pinned_skills,
        mcp_server_ids: r.mcp_server_ids,
        guard_allow: r.guard_allow,
        guard_deny: r.guard_deny,
        network_mode: r.network_mode,
        read_only: r.read_only,
        enabled: r.enabled,
      });
  }, [selected, roles]);

  const create = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    setBusy(true);
    try {
      const role = await createAgentRole({
        name: newName.trim(),
        system_prompt: newPrompt.trim(),
      });
      setNewName("");
      setNewPrompt("");
      await refresh();
      setSelected(role.id);
    } catch (err) {
      setError(err as Error);
    } finally {
      setBusy(false);
    }
  };

  const save = async () => {
    if (selected === null) return;
    setError(null);
    setBusy(true);
    try {
      await updateAgentRole(selected, draft);
      await refresh();
    } catch (err) {
      setError(err as Error);
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    if (selected === null) return;
    setError(null);
    setBusy(true);
    try {
      await deleteAgentRole(selected);
      setSelected(null);
      await refresh();
    } catch (err) {
      setError(err as Error);
    } finally {
      setBusy(false);
    }
  };

  type RoleTextField =
    | "name"
    | "adapter"
    | "guard_allow"
    | "guard_deny"
    | "network_mode";
  const field = (
    label: string,
    key: RoleTextField,
    value: string,
    placeholder?: string,
  ) => (
    <label>
      {label}
      <input
        value={value}
        placeholder={placeholder}
        onChange={(e) => setDraft({ ...draft, [key]: e.target.value })}
      />
    </label>
  );

  return (
    <section>
      <h2>Agent roles</h2>
      <p className="muted">
        Specialized node agents. A workflow's Worker step runs as{" "}
        <code>programmer</code>, its Verifier step as <code>tester</code>. Each
        role carries its own system prompt, pinned skills, MCP subset and tool
        guard, so one plan can dispatch two differently-equipped agents.
      </p>
      {error && <ErrorBox err={error} />}

      {roles === null ? (
        <Loading />
      ) : (
        <div style={{ display: "flex", gap: 16, flexWrap: "wrap" }}>
          <table style={{ minWidth: 320 }}>
            <thead>
              <tr>
                <th>Role</th>
                <th>Adapter</th>
                <th>Access</th>
              </tr>
            </thead>
            <tbody>
              {roles.map((r) => (
                <tr
                  key={r.id}
                  onClick={() => setSelected(r.id)}
                  style={{
                    cursor: "pointer",
                    background: selected === r.id ? "var(--bg2)" : undefined,
                  }}
                >
                  <td>{r.name}</td>
                  <td>{r.adapter}</td>
                  <td>{r.read_only ? "read-only" : "writable"}</td>
                </tr>
              ))}
            </tbody>
          </table>

          <div style={{ flex: 1, minWidth: 360 }}>
            {selected === null ? (
              <p className="muted">Select a role to edit, or create one below.</p>
            ) : (
              <>
                <h3>Edit role</h3>
                <div className="form-grid">
                  {field("Name", "name", draft.name ?? "")}
                  {field("Adapter", "adapter", draft.adapter ?? "")}
                  <label>
                    System prompt
                    <textarea
                      rows={7}
                      value={draft.system_prompt ?? ""}
                      onChange={(e) =>
                        setDraft({ ...draft, system_prompt: e.target.value })
                      }
                    />
                  </label>
                  <label>
                    Pinned skills (comma separated)
                    <input
                      value={join(draft.pinned_skills ?? [])}
                      onChange={(e) =>
                        setDraft({ ...draft, pinned_skills: csv(e.target.value) })
                      }
                    />
                  </label>
                  <label>
                    MCP server ids (comma separated)
                    <input
                      value={join(draft.mcp_server_ids ?? [])}
                      onChange={(e) =>
                        setDraft({
                          ...draft,
                          mcp_server_ids: csv(e.target.value),
                        })
                      }
                    />
                  </label>
                  {field("Guard allow (CSV)", "guard_allow", draft.guard_allow ?? "")}
                  {field("Guard deny (CSV)", "guard_deny", draft.guard_deny ?? "")}
                  {field(
                    "Network mode",
                    "network_mode",
                    draft.network_mode ?? "",
                    "none / restricted / unrestricted",
                  )}
                  <label>
                    <input
                      type="checkbox"
                      checked={draft.read_only ?? false}
                      onChange={(e) =>
                        setDraft({ ...draft, read_only: e.target.checked })
                      }
                    />{" "}
                    Read-only (verifier/tester)
                  </label>
                  <label>
                    <input
                      type="checkbox"
                      checked={draft.enabled ?? false}
                      onChange={(e) =>
                        setDraft({ ...draft, enabled: e.target.checked })
                      }
                    />{" "}
                    Enabled
                  </label>
                </div>
                <div style={{ display: "flex", gap: 8, marginTop: 8 }}>
                  <button type="button" disabled={busy} onClick={save}>
                    Save
                  </button>
                  <button type="button" disabled={busy} onClick={remove}>
                    Delete
                  </button>
                </div>
              </>
            )}

            <h3 style={{ marginTop: 20 }}>New role</h3>
            <form onSubmit={create} className="form-grid">
              <label>
                Name
                <input
                  value={newName}
                  onChange={(e) => setNewName(e.target.value)}
                  placeholder="security-auditor"
                />
              </label>
              <label>
                System prompt
                <textarea
                  rows={4}
                  value={newPrompt}
                  onChange={(e) => setNewPrompt(e.target.value)}
                />
              </label>
              <button type="submit" disabled={busy}>
                Create
              </button>
            </form>
          </div>
        </div>
      )}
    </section>
  );
}
