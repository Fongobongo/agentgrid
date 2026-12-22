import { expect, test } from "vitest";
import type { ModelCatalogView } from "./api";
import { portable, preview } from "./portable";

function catalog(id: number) {
  return {
    items: [id, id + 1].map((n, i) => ({
      id: n,
      tier: "free",
      provider: "test",
      model: "model" + i,
      enabled: true,
      probe_status: "ok",
      base_url: "https://secret.example",
      token_tail: "secret",
    })),
    selection: { front_id: id, brain_id: null, worker_id: id + 1 },
  } as ModelCatalogView;
}
const file = JSON.stringify(portable(catalog(7), { front: [8, 7] }));
test("drops credentials and endpoints, remaps roles and ordered fallbacks", () => {
  expect(file).not.toContain("secret");
  const result = preview(file, catalog(55));
  expect(result.roles).toEqual([["front", [56, 55]]]);
  expect(result.selection).toEqual(catalog(55).selection);
});
test("rejects ambiguous or dangling references", () => {
  const dup = catalog(3);
  dup.items.push(dup.items[0]);
  expect(() => preview(file, dup)).toThrow();
  expect(() => preview(file.replace("[1,0]", "[5,0]"), catalog(3))).toThrow();
});
test("blocks absent targets and discards injected fields", () => {
  const d = JSON.parse(file);
  d.models[0].token = "secret";
  const result = preview(JSON.stringify(d), { ...catalog(3), items: [] });
  expect(result.blocked.length).toBe(2);
  expect(JSON.stringify(result.missing)).not.toContain("secret");
});
test("requires a successful local probe for each fallback", () => {
  const local = catalog(3);
  local.items[1].probe_status = "untested";
  expect(preview(file, local).blocked).toEqual(["test/model1"]);
});
