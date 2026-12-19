import assert from "node:assert/strict";
import { after, test } from "node:test";
import { createServer } from "vite";

const vite = await createServer({ logLevel: "silent", server: { middlewareMode: true, hmr: false, watch: null } });
after(() => vite.close());
const { makeDeck } = await vite.ssrLoadModule("/src/recap/deck.ts");
const { rulerScale } = await vite.ssrLoadModule("/src/recap/cards/Payback.tsx");
const { setLanguage } = await vite.ssrLoadModule("/src/shared/i18n.ts");
setLanguage("en");

function comparison(period, start, tokens, elapsedDays, previousTokens, previousDays, isInProgress = false) {
  return makeDeck({
    period, start, tokens, elapsedDays, previousTokens, previousDays, isInProgress,
    days: [], months: [], agents: [], projects: [], deck: {
      cards: [], costSeries: [], scoreBars: [],
    },
  }, null, false).change;
}

test("a finished report compares daily rates even when the periods differ in length", () => {
  assert.deepEqual(comparison("2026-03", "2026-03-01", 3100, 31, 2800, 28), {
    arrow: "→", percent: "0%", versus: "per day vs February",
  });
  assert.deepEqual(comparison("2028", "2028-01-01", 7320, 366, 3650, 365), {
    arrow: "↑", percent: "100%", versus: "per day vs 2027",
  });
});

test("a running month uses the days each side covers and a running day has no comparison", () => {
  assert.deepEqual(comparison("2026-03", "2026-03-01", 2900, 29, 2800, 28, true), {
    arrow: "→", percent: "0%", versus: "vs same period in February",
  });
  assert.equal(comparison("2026-10-04", "2026-10-04", 50, 1, 100, 1, true), null);
  assert.equal(comparison("2026-10-04", "2026-10-04", 7, 1, 8, 1).percent, "13%");
});

test("the ruler uses bounded, finite tick values through the largest finite totals", () => {
  const normal = rulerScale(9662.4);
  assert.equal(normal.step, 2500);
  for (const value of [0, 0.001, 9662.4, 1.75e308, Number.MAX_VALUE]) {
    const scale = rulerScale(value);
    assert.ok(Number.isSafeInteger(scale.ticks) && scale.ticks >= 2 && scale.ticks <= 10);
    assert.ok(Number.isFinite(scale.maximum) && scale.maximum > 0 && scale.maximum >= value);
    const ticks = Array.from({ length: scale.ticks + 1 }, (_, index) => (index / scale.subdivisions) * scale.step);
    assert.ok(ticks.every(Number.isFinite));
    assert.equal(ticks.at(-1), scale.maximum);
  }
});
