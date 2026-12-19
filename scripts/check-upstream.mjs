// After npm run build. Use the same Playwright overrides as check-card-motion.mjs.
// Runs the bundled settings window with synthetic IPC, without contacting any provider.
import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { isAbsolute, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { preview } from "vite";

const module = process.env.PULSE_PLAYWRIGHT_MODULE || "playwright";
const { chromium } = await import(isAbsolute(module) || module.startsWith(".") ? pathToFileURL(resolve(module)).href : module);
const browser = await chromium.launch({ executablePath: process.env.PULSE_CHROMIUM_EXECUTABLE, headless: true });
const server = await preview({ preview: { host: "127.0.0.1", port: 0 }, logLevel: "error" });
const page = await browser.newPage({ viewport: { width: 920, height: 780 }, colorScheme: "dark" });
page.setDefaultTimeout(5000);
const output = "target/ui-020";
await mkdir(output, { recursive: true });
const errors = [];
page.on("pageerror", e => errors.push(e.message));

try {
  await page.addInitScript(() => {
    const names = { magpie: "Magpie", antigravity: "Antigravity", minimax: "MiniMax", workBuddy: "WorkBuddy",
      openDesign: "Open Design", qoder: "Qoder", codex: "Codex", claudeCode: "Claude Code", deepSeek: "DeepSeek" };
    const ids = Object.keys(names);
    const a = "extension#test";
    const settings = { language: "en", enabledAccounts: ids, detailedCards: [...ids, a], providerOrder: [], splitAccounts: [],
      offeredProviders: [], extraAccounts: [{ id: a, name: "Example", provider: "extension" }], sources: {}, cardParts: {},
      pinnedWindows: {}, ringTints: {}, serverAddresses: {}, balanceBases: {}, balanceBudgets: {}, sessionBrowsers: {},
      accountNames: {}, quotaCurveWindows: {}, quotaCurveSpans: {}, hiddenGroups: {}, readsTokenSpend: true, showsRemaining: false,
      primedProviders: [], primerHours: { start: 7, end: 23 }, primerRunOutcomes: {}, primerRunTimes: {}, lowBalanceAlerts: {},
      isPanelVisible: true, panelSize: "standard", railSpacing: "standard", sideRailShowsPercentages: true, warningThreshold: 80,
      networkProxy: { mode: "system", enabled: false, scheme: "http", port: 0, host: "" }, refreshInterval: { type: "adaptive" } };
    const now = Date.now(), at = new Date(now).toISOString();
    const date = n => new Date(now - n * 86400000).toISOString();
    const windows = ["fiveHour", "weekly"].map((type, i) => ({ id: "w" + i, kind: { type }, usedFraction: 0.38 + i * 0.21,
      resetsAt: new Date(now + (i ? 4 * 86400000 : 3600000)).toISOString(), windowSeconds: i ? 604800 : 18000,
      isExhausted: false, reportsLength: true, label: null, scope: null }));
    const usages = ids.map(provider => ({ account: { provider, slot: "" }, origin: "apiKey", state: { kind: "live" },
      observedAt: at, windows, creditBalance: null, plan: "Team" }));
    usages.push({ account: { provider: "extension", slot: "test" }, state: { kind: "live" }, origin: "extension",
      observedAt: at, windows, metrics: [{ id: "speed", label: "Throughput", value: 41, unit: "tok/s",
        history: [{ t: date(1), v: 20 }, { t: at, v: 41 }] }] });
    const count = { tokens: 15000, cost: 0.03, unpricedTokens: 0, unclassifiedTokens: 0, tally: { input: 10000, output: 5000 } };
    const summary = { ...count, hasTokenBreakdown: true, hasPartialCounts: false, agents: [{ ...count, agent: "codex" }],
      models: [{ ...count, name: "GPT-5", agents: ["codex"], share: 1 }], unpricedModels: [],
      days: [{ ...count, date: at }], months: [], hours: {}, currentStreak: 1, longestStreak: 1 };
    const model = { ...summary, rawIds: ["gpt-5"], name: "GPT-5", trendIsHourly: false, averageSpeed: 15,
      averageFirstToken: 0.7, cacheHitRate: 0.37, costBreakdown: { input: 0.01, output: 0.02, cacheRead: 0, cacheWrite: 0 },
      trend: [4, 3, 2, 1, 0].map(n => ({ start: date(n), tokens: 1600 + 350 * n, firstToken: 0.45 + 0.2 * n,
        tokensPerSecond: 13 + n, cacheHitRate: 0.43 - n * 0.03 })) };
    const overview = { summary, agent: null, model, agents: [{ id: "codex", name: "Codex", icon: "openai" }],
      noRecords: [], activity: { weeks: [], total: count.tokens, activeDays: 1, cuts: [] }, lists: null,
      recap: { month: "2026-10", year: "2026" } };
    const events = new Map(), callbacks = new Map();
    let n = 0;
    const emit = (event, payload) => {
      for (const [id, name] of events) if (name === event) callbacks.get(id)?.({ id, event, payload: structuredClone(payload) });
    };
    const rates = { maxRate: 1000000, custom: {}, defaultRate: { price: { input: 1, output: 2, cacheRead: null, cacheWrite: null }, source: "modelsDev" } };
    window.audit = { settings, reports: [], periods: [], approvals: [], prices: [], copied: "" };
    Object.defineProperty(navigator, "clipboard", { value: { writeText: async text => { window.audit.copied = text; } } });
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: (_, id) => events.delete(id) };
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: "settings" }, currentWebview: { label: "settings" } },
      transformCallback: fn => { callbacks.set(++n, fn); return n; }, unregisterCallback: id => callbacks.delete(id),
      invoke: async (cmd, args) => {
        switch (cmd) {
          case "plugin:event|listen": events.set(args.handler, args.event); return args.handler;
          case "plugin:event|unlisten": events.delete(args.eventId); return;
          case "get_settings": return structuredClone(settings);
          case "get_snapshot": return { usages, refreshing: [] };
          case "list_providers": return ids.map(id => ({ id, name: names[id], multipleAccounts: id === "magpie" }));
          case "spend_card_providers": return ["antigravity", "codex", "claudeCode"];
          case "get_display_currency": return { currency: "USD", manualRate: null, fetchedRate: null, updatedAt: null };
          case "server_replies": return [{ endpoint: "GET https://fixture.invalid", status: 200, body: "local-only-body" }];
          case "update_settings":
            if (args.extensionConsent) window.audit.approvals.push(args.extensionConsent);
            Object.assign(settings, args.patch); emit("settings-changed", settings); return structuredClone(settings);
          case "get_placement": return { dock: { type: "edge", value: "right" } };
          case "estimated_value": case "antigravity_folders_list": return [];
          case "quota_series": return [0.01, 0.06, 0.14, 0.14, 0.26, 0.38].map((used, i) =>
            ({ at: now - (5 - i) * (args.span === "week" ? 100000000 : 2000000), used, cycle: 0 }));
          case "account_history": return { read: "unsupported" };
          case "qoder_credit_days": return [{ date: at, used: 43, charged: 31 }];
          case "open_recap": window.audit.reports.push(args.period); return;
          case "spend_overview": window.audit.periods.push(args.period); return structuredClone(overview);
          case "get_custom_model_prices": return structuredClone(rates);
          case "save_custom_model_prices":
            window.audit.prices.push(args.change);
            if (args.change.action === "set") rates.custom["gpt-5"] = args.change.price;
            else rates.custom = {};
            emit("spend-changed"); return;
          default: return null;
        }
      },
    };
  });
  const main = page.locator("main");
  const selectPane = name => page.locator("nav").getByRole("button", { name, exact: true }).click();
  const field = name => main.getByLabel(name, { exact: true });
  const button = name => main.getByRole("button", { name, exact: true });
  const disclosure = name => main.locator("summary").filter({ hasText: name });
  const toggle = name => main.getByRole("switch", { name, exact: true });
  const fits = () => main.evaluate(node => node.scrollWidth <= node.clientWidth + 1);
  const snap = async name => {
    assert.ok(await fits(), name + " overflow");
    await page.screenshot({ path: output + "/" + name + ".png" });
  };
  await page.goto(server.resolvedUrls.local[0] + "settings.html?pane=account:magpie");
  await main.getByRole("radio", { name: "7 days", exact: true }).click();
  const curve = main.getByRole("img", { name: /7 days/ });
  await curve.focus();
  await curve.press("ArrowLeft");
  assert.match(await curve.getAttribute("aria-label"), /26%/);
  await disclosure("Card contents").click();
  await toggle("Usage curve").click();
  await toggle("Detailed card").click();
  assert.equal(await disclosure("Card contents").count(), 0);
  await toggle("Detailed card").click();
  await disclosure("Card contents").click();
  assert.equal(await toggle("Usage curve").getAttribute("aria-checked"), "true");
  await snap("curve");
  await disclosure("Connection diagnostics").click();
  await disclosure("Server replies").click();
  await main.getByText("local-only-body").waitFor();
  await button("Copy diagnostics").click();
  const copied = await page.evaluate(() => window.audit.copied);
  assert.match(copied, /provider: magpie/);
  assert.doesNotMatch(copied, /local-only-body|fixture.invalid/);
  for (const name of ["WorkBuddy", "Open Design", "DeepSeek"]) {
    await selectPane(name);
    await field("Read usage from").selectOption("browserSession");
    assert.equal(await field("Read usage from").inputValue(), "browserSession");
  }
  await selectPane("MiniMax");
  await field("API key").fill("discard-draft");
  await field("Site").selectOption("china");
  assert.equal(await field("API key").inputValue(), "");
  await selectPane("Qoder");
  await toggle("Show each part of the credits").click();
  await main.getByText("Charged 31", { exact: true }).first().waitFor();
  await selectPane("Example");
  await toggle("Show in panel").click();
  await main.getByText("Throughput", { exact: true }).waitFor();
  assert.deepEqual(await page.evaluate(() => window.audit.approvals), ["extension#test"]);
  await selectPane("Token spend");
  await page.setViewportSize({ width: 720, height: 580 });
  await button("Daily Recap").waitFor();
  assert.ok(await button("Daily Recap").evaluate(node => {
    const row = node.closest(".row").getBoundingClientRect();
    return [...node.parentElement.children].every(child => {
      const bounds = child.getBoundingClientRect();
      return bounds.left >= row.left && bounds.right <= row.right;
    });
  }), "narrow recap buttons must remain inside their row");
  await page.setViewportSize({ width: 920, height: 780 });
  for (const label of ["Daily Recap", "Weekly Recap", "Monthly Recap", "Yearly Recap"]) await button(label).click();
  assert.deepEqual(await page.evaluate(() => window.audit.reports), ["day", "week", "month", "year"]);
  await field("Counting").selectOption("custom");
  await field("First day").fill("2025-01-05");
  await field("Last day").fill("2025-02-06");
  await page.waitForFunction(() => window.audit.periods.at(-1)?.last === "2025-02-06");
  assert.deepEqual(await page.evaluate(() => window.audit.periods.at(-1)), { kind: "custom", first: "2025-01-05", last: "2025-02-06" });
  await main.locator("button.drill").filter({ hasText: "GPT-5" }).click();
  await main.getByRole("slider", { name: "Tokens/s" }).focus();
  assert.equal(await main.getByRole("slider").count(), 4);
  await snap("model");
  await button("Change…").click();
  await field("Input").fill("-12");
  assert.ok(await button("Save").isDisabled());
  await field("Input").fill("1e308");
  assert.ok(await button("Save").isDisabled());
  await field("Input").fill("3.5");
  await button("Save").click();
  await button("Restore default").click();
  assert.deepEqual(await page.evaluate(() => window.audit.prices.map(change => change.action)), ["set", "restore"]);
  await page.setViewportSize({ width: 720, height: 580 });
  await snap("narrow");
  assert.deepEqual(errors, []);
  console.log("Passed quota curves, card choices, diagnostic isolation, site switching, extensions, Qoder, recaps, date range, trends and price changes.");
} catch (error) {
  await page.screenshot({ path: output + "/failure.png" });
  console.error(errors);
  throw error;
} finally {
  await browser.close();
  await server.close();
}
