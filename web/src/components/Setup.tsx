import { useEffect, useState } from "react";
import {
  getTelegramIntegration,
  listNodes,
  listRepos,
  listModelCatalog,
  listModelFallbacks,
  saveCatalogEntry,
  selectCatalogModels,
  saveModelFallbacks,
} from "../api";
import { portable, preview } from "../portable";

export default function Setup() {
  const [steps, setSteps] = useState<string[]>([]);
  const [plan, setPlan] = useState<ReturnType<typeof preview>>();
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  async function check() {
    const checks = [
      listNodes().then((ns) =>
        ns.some((n) => n.status === "online") ? "Online" : "Connect a node",
      ),
      listRepos().then((rs) =>
        rs.length ? `${rs.length} registered` : "Add a repository",
      ),
      listModelCatalog().then((c) =>
        Object.values(c.selection).every(Boolean)
          ? "Roles selected"
          : "Choose models",
      ),
      getTelegramIntegration().then((t) =>
        t.enabled && t.bot_token_set
          ? t.autostart
            ? "Autostart enabled"
            : "Autostart off"
          : "Optional",
      ),
    ];
    setSteps(
      await Promise.all(checks.map((p) => p.catch(() => "Unavailable"))),
    );
  }
  useEffect(() => {
    void check();
  }, []);

  async function action(fn: () => Promise<void>) {
    setBusy(true);
    setNotice("");
    try {
      await fn();
    } catch (e) {
      setNotice(String(e));
    } finally {
      setBusy(false);
    }
  }
  async function download() {
    const catalog = await listModelCatalog();
    const data = portable(catalog, (await listModelFallbacks()).roles);
    const text = JSON.stringify(data, null, 2);
    preview(text, catalog);
    const link = document.createElement("a");
    link.href = URL.createObjectURL(
      new Blob([text], { type: "application/json" }),
    );
    link.download = "agentgrid-models.json";
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
  }
  async function apply(add: boolean) {
    if (!plan) return;
    setPlan(undefined);
    try {
      if (add) {
        for (const model of plan.missing)
          await saveCatalogEntry({ ...model, enabled: false });
        setNotice(
          "Added disabled models. Configure endpoints and keys, enable the models you need and reopen the file.",
        );
      } else {
        if (plan.blocked.length)
          throw new Error("Resolve unavailable models first");
        for (const [role, ids] of plan.roles)
          await saveModelFallbacks(role, ids);
        await selectCatalogModels(plan.selection);
        setNotice("Model selection and listed fallback chains saved.");
      }
    } catch (e) {
      throw new Error(
        `Some changes may have been saved. Check the catalog before retrying. ${e}`,
      );
    } finally {
      await check();
    }
  }

  return (
    <>
      <h3>Server setup</h3>
      <ol>
        {["nodes", "repos", "model-catalog", "telegram"].map((path, i) => (
          <li key={path}>
            <a href={"#/" + path}>
              {["Nodes", "Repositories", "Model catalog", "Telegram"][i]}
            </a>{" "}
            · {steps[i] ?? "Checking…"}
          </li>
        ))}
      </ol>
      <button onClick={check}>Refresh checks</button>
      <h3>Transfer model settings</h3>
      <p>
        Export model names, providers, tiers, role selections and ordered
        fallbacks. Keys and endpoints stay on this server. Import matches local
        models by provider, tier and name.
      </p>
      <button disabled={busy} onClick={() => action(download)}>
        Export JSON
      </button>{" "}
      <label>
        Preview import{" "}
        <input
          type="file"
          accept=".json"
          disabled={busy}
          onChange={(e) => {
            const file = e.target.files?.[0];
            e.target.value = "";
            setPlan(undefined);
            if (file)
              void action(async () => {
                if (file.size > 2_000_000) throw new Error("File exceeds 2 MB");
                setPlan(preview(await file.text(), await listModelCatalog()));
              });
          }}
        />
      </label>
      {plan && (
        <>
          <ul>
            {plan.summary.map((line) => (
              <li key={line}>{line}</li>
            ))}
          </ul>
          {plan.missing.length > 0 && (
            <details>
              <summary>{plan.missing.length} missing models</summary>
              <ul>
                {plan.missing.map((m) => (
                  <li key={JSON.stringify(m)}>
                    {m.provider}/{m.model} ({m.tier})
                  </li>
                ))}
              </ul>
              <button disabled={busy} onClick={() => action(() => apply(true))}>
                Add missing models as disabled
              </button>
            </details>
          )}
          {plan.blocked.length ? (
            <p>
              Enable the required models and verify fallbacks with a successful
              probe first — {plan.blocked.join(", ")}
            </p>
          ) : (
            <button disabled={busy} onClick={() => action(() => apply(false))}>
              Replace selections and listed fallbacks
            </button>
          )}
          <button disabled={busy} onClick={() => setPlan(undefined)}>
            Cancel
          </button>
        </>
      )}
      {notice && <p role="status">{notice}</p>}
    </>
  );
}
