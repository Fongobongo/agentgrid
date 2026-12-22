import type { CatalogEntryView, ModelCatalogView } from "./api";

type Model = Pick<CatalogEntryView, "provider" | "tier" | "model">;
const keys = ["front_id", "brain_id", "worker_id"] as const;
function identity({ provider, tier, model }: Model) {
  if (
    ![provider, model].every(
      (s) => typeof s === "string" && /^\S{1,128}$/.test(s),
    ) ||
    !["paid", "free"].includes(tier)
  )
    throw new Error("Invalid model");
  return JSON.stringify([provider, tier, model]);
}

export function portable(
  catalog: ModelCatalogView,
  roles: Record<string, number[]>,
) {
  const models = catalog.items.map(({ provider, tier, model }) => ({
    provider,
    tier,
    model,
  }));
  const index = (id: number) => {
    const i = catalog.items.findIndex((m) => m.id === id);
    if (i < 0) throw new Error("Catalog contains a stale reference");
    return i;
  };
  return {
    version: 1,
    models,
    selection: Object.fromEntries(
      keys.map((k) => [
        k,
        catalog.selection[k] === null ? null : index(catalog.selection[k]),
      ]),
    ),
    roles: Object.fromEntries(
      Object.entries(roles).map(([role, ids]) => [role, ids.map(index)]),
    ),
  };
}

export function preview(text: string, local: ModelCatalogView) {
  const data = JSON.parse(text);
  if (
    data?.version !== 1 ||
    !Array.isArray(data.models) ||
    !data.selection ||
    !data.roles ||
    typeof data.roles !== "object" ||
    Array.isArray(data.roles)
  )
    throw new Error("Invalid AgentGrid catalog file");
  const byKey = new Map(local.items.map((m) => [identity(m), m]));
  const models: Model[] = data.models.map(
    ({ provider, tier, model }: Model) => ({ provider, tier, model }),
  );
  const names = models.map(identity);
  if (new Set(names).size !== names.length || byKey.size !== local.items.length)
    throw new Error("Ambiguous provider, tier and model combination");
  const missing = models.filter((m) => !byKey.has(identity(m)));
  const blocked = new Set<string>();
  const resolve = (i: number, fallback = false) => {
    if (!Number.isInteger(i) || !models[i])
      throw new Error("Invalid model reference");
    const model = byKey.get(names[i]);
    if (
      !model?.enabled ||
      model.status === "retired" ||
      (fallback && model.probe_status !== "ok")
    )
      blocked.add(models[i].provider + "/" + models[i].model);
    return model?.id ?? -1;
  };
  const selection = Object.fromEntries(
    keys.map((k) => [
      k,
      data.selection[k] === null ? null : resolve(data.selection[k]),
    ]),
  ) as unknown as ModelCatalogView["selection"];
  const roles = Object.entries(data.roles).map(([role, chain]) => {
    if (
      !/^[a-zA-Z0-9_-]{1,64}$/.test(role) ||
      !Array.isArray(chain) ||
      new Set(chain).size !== chain.length
    )
      throw new Error("Invalid fallback chain");
    return [role, chain.map((id) => resolve(id, true))] as const;
  });
  const describe = (i: number | null) =>
    i === null
      ? "none"
      : `${models[i].provider}/${models[i].model} (${models[i].tier})`;
  const summary = [
    ...keys.map(
      (k) => k.replace("_id", "") + " → " + describe(data.selection[k]),
    ),
    ...roles.map(
      ([role]) =>
        role + " fallbacks → " + data.roles[role].map(describe).join(", "),
    ),
  ];
  return { missing, blocked: [...blocked], roles, selection, summary };
}
