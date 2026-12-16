import { useEffect, useState } from "react";
import {
  deleteConversation,
  getChatConversation,
  listConversations,
} from "../api";
import { ErrorBox, Loading, fmtTime } from "./util";

/** Chat sessions created by Telegram/UI. A session keeps the composed message
 * history, so switching back to one and sending text continues that thread. */
export default function Chats() {
  const [rows, setRows] = useState<{ id: string; adapter: string; repository: string; created_at: string }[] | null>(null);
  const [error, setError] = useState<Error | null>(null);
  const [chatId, setChatId] = useState("389318851");
  const [active, setActive] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = () => {
    listConversations()
      .then(setRows)
      .catch((e) => setError(e instanceof Error ? e : new Error(String(e))));
  };
  useEffect(() => {
    refresh();
  }, []);

  const loadActive = () => {
    const id = Number(chatId);
    if (!Number.isFinite(id)) return;
    getChatConversation(id)
      .then((d) => setActive(d.conversation_id))
      .catch((e) => setError(e instanceof Error ? e : new Error(String(e))));
  };

  const remove = async (id: string) => {
    setError(null);
    setBusy(true);
    try {
      await deleteConversation(id);
      if (active === id) setActive(null);
      refresh();
    } catch (e) {
      setError(e instanceof Error ? e : new Error(String(e)));
    } finally {
      setBusy(false);
    }
  };

  return (
    <section>
      <h2>Chat sessions</h2>
      <p className="muted">
        Sessions keep conversation history. In Telegram use /chats, /chat &lt;n&gt;,
        /chat new &lt;adapter&gt; and /chat delete &lt;n&gt;. Deleting here also
        removes the messages and unbinds the chat.
      </p>
      {error && <ErrorBox err={error} />}
      <div style={{ display: "flex", gap: 8, alignItems: "end", marginBottom: 12 }}>
        <label>
          Telegram chat id
          <input value={chatId} onChange={(e) => setChatId(e.target.value)} />
        </label>
        <button type="button" onClick={loadActive}>
          Show active session
        </button>
        {active && <span className="muted">active: {active}</span>}
      </div>
      {rows === null ? (
        <Loading />
      ) : (
        <table>
          <thead>
            <tr>
              <th>Session</th>
              <th>Adapter</th>
              <th>Project</th>
              <th>Created</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => (
              <tr key={r.id}>
                <td>
                  <code>{r.id}</code>
                  {active === r.id ? " *" : ""}
                </td>
                <td>{r.adapter}</td>
                <td>{r.repository || "-"}</td>
                <td>{fmtTime(r.created_at)}</td>
                <td>
                  <button type="button" disabled={busy} onClick={() => remove(r.id)}>
                    Delete
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </section>
  );
}
