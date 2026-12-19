// Run a packaged Windows binary against an isolated, synthetic Pulse profile.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const exe = resolve(process.argv[2] || "target/x86_64-pc-windows-msvc/release/pulse.exe");
const root = mkdtempSync(join(tmpdir(), "pulse-cli-"));
const data = join(root, "Pulse");
const env = {
  APPDATA: root, LOCALAPPDATA: root, HOME: root, USERPROFILE: root, TEMP: root, TMP: root,
  SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR, PATH: join(process.env.SystemRoot, "System32"),
};
function run(args, status = 0) {
  const result = spawnSync(exe, args, { env, cwd: root, timeout: 30000, windowsHide: true, encoding: "utf8" });
  assert.equal(result.error, undefined);
  assert.equal(result.status, status, args.join(" ") + " " + result.stderr);
  if (status) { assert.equal(result.stdout, ""); return; }
  return JSON.parse(result.stdout);
}
try {
  assert.deepEqual(run(["--json"]).accounts, []);
  assert.deepEqual(readdirSync(root), []);
  mkdirSync(data);
  const settings = { enabledAccounts: ["codex"], readsTokenSpend: false, unrelated: "private fixture" };
  const cache = [{ account: { provider: "codex", slot: "" }, windows: [
    { id: "week", kind: { type: "weekly" }, usedFraction: 0.88, windowSeconds: 604800 },
    { id: "short", kind: { type: "fiveHour" }, usedFraction: 0.24, windowSeconds: 18000 },
  ], observedAt: new Date().toISOString(), state: { kind: "live" }, origin: "helper" }];
  const path = join(data, "settings.json");
  writeFileSync(path, JSON.stringify(settings));
  writeFileSync(join(data, "cache.json"), JSON.stringify(cache));
  const report = run(["--json"]);
  assert.equal(report.accounts.length, 1);
  assert.equal(report.accounts[0].headline.windowId, "short");
  assert.equal(report.accounts[0].headline.usedPercent, 24);
  assert.doesNotMatch(JSON.stringify(report), /private fixture/);
  assert.deepEqual(readdirSync(data).sort(), ["cache.json", "settings.json"]);
  assert.equal(readFileSync(path, "utf8"), JSON.stringify(settings));
  run(["--recap", "2026-10-02"], 2);
  writeFileSync(path, JSON.stringify({ ...settings, readsTokenSpend: true, recapHidesProjects: true }));
  run(["--recap", "bogus"], 2);
  const day = run(["--recap", "2026-10-02"]);
  assert.equal(day.period, "2026-10-02");
  assert.equal(day.tokens, 0);
  console.log("Packaged --json and --recap passed with an isolated Windows profile.");
} finally {
  rmSync(root, { recursive: true, force: true });
}
