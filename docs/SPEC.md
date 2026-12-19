# Pulse for Windows — Port Specification

Windows port of [qunqin24/Pulse](https://github.com/qunqin24/Pulse) (macOS, Swift, Apache-2.0, original baseline v1.8.3).
The [Windows v0.2.0 porting notes](UPSTREAM.md) track changes through the upstream v1.22.1 release.
Goal: same product, same UI/UX, on Windows 10/11. Upstream is the reference for every behaviour and
every number below; when this document and upstream disagree, upstream wins unless this document
lists the difference under **Deliberate differences**.

## 1. Stack

| Layer | Tech | Location |
|---|---|---|
| Core (providers, store, cache, refresh, alerts, `--json`) | Rust 2021, `tokio`, `reqwest` (rustls), `serde` | `crates/pulse-core` |
| Shell (windows, tray, shortcuts, deep links, autostart, updater) | Tauri 2 | `src-tauri` |
| UI (panel, card, settings, recap) | React 18 + TypeScript + Vite, plain CSS + `motion` | `ui/` |
| Locales | flat JSON converted from upstream `.strings` | `locales/*.json` |
| Provider icons | upstream SVGs (LobeHub icons) | `assets/icons/` |

`pulse-core` has **no Tauri dependency**: `pulse.exe --json` runs the core headless.

## 2. Deliberate differences from upstream

| Upstream (macOS) | Windows | Why |
|---|---|---|
| Bot mark animation (`Panel/BotMark`) | removed; the plain provider icon is always drawn | owner decision |
| Notch berth / notch alert | removed | no notch on Windows |
| Liquid Glass | Win11 Acrylic (`window-vibrancy`) + the same `PanelGlass.dim` black scrim | no lensing API on Windows |
| SF Pro Rounded | `"SF Pro Rounded"` if installed, else **Nunito** (bundled, OFL) then Segoe UI Variable | SF fonts may not ship on non-Apple platforms |
| SF Symbols in settings | Lucide icons (MIT) chosen to match | same licensing reason |
| Traffic-light title bar | native Windows caption buttons; window content identical | owner decision |
| `NSStatusItem` menu bar | system tray icon + menu; `MenuDashboard` becomes a tray popup | platform |
| Keychain / `keys.dat` key derived from the Mac | DPAPI (`CryptProtectData`, user scope) | platform |
| Browser cookie import (Chrome/Edge app-bound encryption) | WebView2 login for DeepSeek and OpenCode, manually supplied sessions for other browser-based routes | Chrome ≥127 cookies cannot be decrypted by other processes |
| Sparkle | Tauri updater (GitHub Releases); a scheduled check that finds a release posts one toast per version (click opens About), and a failed one retries after 10 minutes | platform |
| Raycast integration | not ported | owner decision |
| Providers | First 20 (§6), ten additional providers, local and remote Magpie gateways, and opt-in Windows extensions | Windows integration |
| Card defaults | Detailed cards on, top model limited to the last seven local calendar days | Windows preference |
| Estimated value on added accounts | Claude/Codex added accounts are estimated when their billing identity is the local CLI login, and has been since the window opened; the default account keeps upstream's estimate | owner decision; local spend must belong to the account whose percentage is used |
| A spent limit fills the ring, whichever way it counts | On by default, with a "Keep ring filled when exhausted" switch; off, a countdown fraction on the panel (outer and second), the tray and the dashboard bar is the true remainder, down to 0%. The panel and tray tracks turn red (the panel's dimmed to 0.35, so an empty ring never reads as the full arc it replaced); the dashboard keeps its existing red spent caption (owner-approved #29) | the full arc hid how much was truly left while counting down |
| The ring shows the fullest limit unless one is pinned | Unpinned, the ring shows the five-hour limit when the account reports one (account-wide first, then the fullest five-hour), else the fullest; the second ring keeps the fullest of the rest, so weekly stays in sight. Applies to the panel, tray and dashboard (owner-approved) | the five-hour window is the one that moves while working |

## 3. Layout tokens (all multiplied by `scale`)

`scale` = Small 0.82 / Standard 1 / Large 1.22. `spacing` = Tight 0.6 / Standard 1 / Loose 1.4.
Source of truth: `ui/src/panel/layout.ts`, a line-for-line port of `DockLayout`, `DetailCardLayout`,
`FloatingPanelController.Layout`. Keep names identical to upstream so diffs stay readable.

Rail: width 64, ring Ø36, ring line 4, ring→text 6 (11 with window clock), percent font 13 medium rounded,
percent text 16h × 38w, item spacing 30×spacing, vertical padding 46, horizontal padding 10, corner 26,
flare 24h × 38w (round ends: corner = width/2), second ring Ø26 line 2.5, collapsed sliver 6 × 96 (hit 20).
Card: width 250, padding 18, corner (ringØ + ringLine)/2, pointer 20w × 40h, gap 8, content spacing 14,
row spacing 7, bar 6, header 19, title 14 semibold, row 11.5, message 12, footnote 11, header icon 16.
Colours: good `rgb(0,230,140)`, caution `rgb(255,194,38)`, warning `rgb(255,79,66)`, spent `rgb(217,23,33)`.
Thresholds: green < 0.5, amber < warningThreshold (default 0.75), red above, spent from the provider's flag or ≥ 1.
Track opacity 0.18 (ring), 0.17 (bar). Selected ring scale 1.06, halo radius 10 at 0.42 opacity.

Motion: arc spring (response 0.5, damping 0.85); card spring 0.28 s; row insert opacity + 6pt drop
0.14 s after 0.06 s, removal 0.06 s; header in 0.1 s out 0.06 s; rings fade in 0.18 s after 0.12 s on expand,
out 0.10 s on collapse; refresh mark sweep 0.16 / 0.85 s; busy mark sweep 0.22 / 1.0 s.

## 4. Panel window (the hard part)

- One transparent, borderless, always-on-top, **non-activating** window
  (`WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED`), skip taskbar, sized by `Layout.size(edge)`,
  rounded **up** to whole pixels (DIP). The window never resizes while a card opens; the card is an
  overlay on the rail. Axis change (side ↔ top) may resize.
- Click-through: the window is `WS_EX_TRANSPARENT` except while the pointer is inside the **outline** of
  the rail's berth or the open card — the same SVG paths the UI sends for the acrylic (`Shapes`, parsed
  by `outline::parse`/`contains`, tested per point at the monitor's DPI). Not their bounding rectangles: a
  card's full-width hover band and a rail's rectangular corners must not take clicks meant for the app
  behind. A Rust pointer sampler (60 Hz while near, ~8 Hz idle) toggles the style and drives hover
  enter/leave — mirroring upstream's "enter from tracking, leave from sampling". The style is also
  re-asserted from the UI thread, because Tao owns `GWL_EXSTYLE` too: when it shows the window it
  recomputes the extended styles from its own cached flags, and `skip_taskbar` only removes the taskbar
  tab rather than clearing `WS_EX_APPWINDOW`, so `WS_EX_TOOLWINDOW`, `WS_EX_LAYERED` and the pointer's
  `WS_EX_TRANSPARENT` are lost and `WS_EX_APPWINDOW` returns. (`WS_EX_NOACTIVATE` survives: the window is
  built `focusable(false)`, which makes Tao emit it.) A pass queued after each `show`, and the sampler's
  per-tick check, repair the styles whenever Win32 has drifted from the desired state. `WM_NCHITTEST`'s
  `HTTRANSPARENT` is deliberately not used (it only skips windows on the same thread, so it cannot pass a
  click to another process); `WS_EX_TRANSPARENT` does, whatever the stacking. Until the UI reports its
  shapes the first time the sampler falls back to the rail/card rects it is also sent; after that first
  report the outlines are authoritative, so a report with no shapes leaves the whole window
  click-through instead of falling back to a rectangle.
- Drag: press on the rail starts a native move loop driven from Rust; on release `PanelPlacement`
  snaps to the nearest edge within the snap distance or stays free. Click (no drag) on a ring refreshes it.
  Right-click opens the panel menu.
- Hide-until-pointed (auto-collapse), follow-active-display, hide-in-full-screen (foreground window
  covers its monitor) behave as upstream.
- Multi-monitor and per-monitor DPI: every geometry value is in DIPs; convert at the Win32 boundary only.

## 5. Core model (Rust ↔ TS, serde camelCase)

Ported 1:1 from `Usage/ProviderUsage.swift`: `UsageWindow { id, kind, scope, usedFraction, windowSeconds,
resetsAt, reportsLength, estimate, isExhausted, nextExpiry, label }`, `ProviderUsage { account, windows,
observedAt, state, plan, creditBalance, creditRemaining, origin, isCached }`, `Unavailability` (string enum,
same case names; messages are localized in the UI from the same English keys).
Rules ported verbatim: `percentValue` (never 0 when used, never 100 when not all), `headlineWindow`,
`secondWindow`, `current(at)`, `hasTurnedOver`, `elapsedFraction`.

Estimated value keeps upstream's formula and thresholds: this PC's API-equivalent spend during
the window, up to the usage observation, divided by the account's used fraction (at least 5%
used and $0.20 spent). The default account is the local CLI login and keeps upstream's estimate
unchanged. Estimates on added accounts are a Windows difference approved by the owner: Claude
uses both user and organization UUIDs from the existing OAuth profile request; Codex uses both
user and workspace IDs from the token used for the existing usage request. Names, emails and
account order are not matching evidence. The IDs stay in memory and are omitted from IPC JSON
and persisted usage caches.

Local transcripts do not reliably record billing identity. An added account is estimated only
for windows opened after its identity became the local login. Pulse records that moment in
`local-logins.json` (a SHA-256 of the identity, never the IDs): the login file's time when first
seen, and on a switch the later of the login file's time and when the previous login was last
seen. Token renewals and metadata rewrites (Claude Code writes `.claude.json` every session) do
not move it. The identity is read again after the scan; a switch during it gives no estimate.
Switching away and back while Pulse is not running cannot be detected. Missing identity, helper-only
readings without identity, stale readings, incomplete logs and unpriced tokens in the window
also suppress estimates. `CLAUDE_CONFIG_DIR` and `CODEX_HOME` are honored; Claude's new metadata
path remains `WINDOWS-PATH: unverified` until validated on a real installation. This does not
reconstruct historical account ownership or distinguish simultaneous clients using different
credentials while sharing one transcript directory. The provider's "this PC" activity section
retains its existing first-account placement, independently of account-specific estimates.

Provider trait:

```rust
#[async_trait]
pub trait UsageService: Send + Sync {
    fn provider(&self) -> Provider;
    async fn fetch(&self, ctx: &FetchContext, account: &AccountKey) -> ProviderUsage;
}
```

`FetchContext` gives HTTP client (proxy-aware), secrets store, settings snapshot, clock. Profiled
providers implement `ProviderProfile` (data + one parse fn) instead; see `crates/pulse-core/src/providers/profiled/`.

IPC: Tauri commands `get_snapshot`, `refresh(account?)`, `get_settings`, `set_setting(key, value)`;
events `usage-changed`, `settings-changed`, `pointer` (hover/drag state from the sampler).

## 6. First providers and who ports them

| Tier | Providers |
|---|---|
| Opus (hand-written, OAuth / logs / helper processes) | Claude Code, Codex, Cursor, GitHub Copilot, Antigravity, Kiro |
| Sonnet (hand-written, key or console session) | DeepSeek, Kimi Code, Z.ai, MiniMax, OpenCode Go, Grok |
| Haiku (profiled) | Gemini, Windsurf, OpenAI API, Amp, Augment, Factory, Warp, Moonshot |

Each provider port must: read upstream `Sources/Pulse/Providers/...` and `Docs/providers/<name>.md`,
map macOS paths to Windows (`%USERPROFILE%`, `%APPDATA%`, `%LOCALAPPDATA%`), and pass the upstream
fixtures copied to `crates/pulse-core/tests/fixtures/<provider>/`.

## 7. Delegation contract

Every sub-agent task states: files it may touch, the upstream files to port, the template to copy,
and the command that must pass (`cargo test -p pulse-core <filter>` or `npm run typecheck`).
A task is accepted only when that command passes; Opus spot-checks rather than re-reading.

## 8. Phases

1. Skeleton: core model + mock data, panel window, rail, rings, card, settings shell. ← current
2. First 5 providers end to end (Claude Code, Codex, Cursor, Copilot, Gemini).
3. Remaining 15 providers.
4. Token spend, recap, notifications, tray reading, window starter.
5. Packaging, updater, localization review.
