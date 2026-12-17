# AGENTS.md

Instructions for coding agents working in the Aeris Terminal repository.

Aeris is a local-first Rust/GPUI trading terminal shipped publicly for Windows x64 and macOS Apple silicon (`RELEASES.md` is the release record; downloads at `https://aeristerminal.com/download/`). Treat every edit as a change to a production product: durable user state written by any released version must keep opening and migrating, and a user-visible capability ships only when verified on the real path.

---

## Core principles

Every change must satisfy all five principles:

1. **Proper architecture:** Keep state and behavior at their authoritative owner. Preserve crate layering, single ownership, and `tools/naming_check` invariants. Never bypass an owner with duplicate state or parallel paths.
2. **Clean code:** Small, cohesive functions, clear names, explicit errors, no dead paths, no speculative abstractions, no unreasoned lint suppressions.
3. **Scalable:** Keep queues, caches, memory, retries, and background work bounded with explicit overflow/cancellation. Never claim performance that was not measured.
4. **Maintainable:** Narrow interfaces, clear ownership, deterministic tests, minimal blast radius.
5. **Built for the long run:** Preserve durable state, backward-compatible migrations, crash recovery, and reproducible verification.

## Anti-regression discipline

- **Existing tests and UX decisions are contracts.** Never silently weaken, delete, or rewrite an existing test or deliberate user-facing behavior just to make a new change pass. If a task conflicts with an existing test or prior design choice, surface the tradeoff to the user first.
- **Keep changes scoped.** One coherent concern per change; do not bundle unrelated visual/token sweeps with functional fixes. Review `git diff` for unintended side effects outside scope before finishing.
- **Sync docs when contracts change.** If a deliberate rule in `AGENTS.md`, `CSS.md`, or `crates/study_sdk/aeris_script.md` changes, update it in the same commit.

---

## Git & workflow

- Work on `main` only unless explicitly asked to use a branch. Start every task with `git status --short --branch`.
- Preserve unrelated worktree changes. Never reset, checkout over, stash, or delete files you do not own.
- Use `type(scope): outcome` commits, push verified work directly to `origin/main`, never force-push, and never add agent/harness attribution (`Co-authored-by`, `Generated-by`, etc.).
- Read the real call path before editing, make the smallest complete fix at the authoritative owner, and edit files with native file tools (no ad-hoc Python/`sed`/heredoc patch scripts unless genuinely bulk mechanical, announced upfront).

---

## Architecture & ownership

The desktop is a **single process** (never reintroduce a secondary local market process or local process transport). `tools/naming_check` is the authoritative executable gate for crate layering, provider neutrality, fencing, ratchets, markdown inventory, and CI hygiene.

| Layer / Crate | Authoritative owner of | Key boundaries |
|---|---|---|
| `aeris_market_runtime` | `MarketEngine` (single market-demand & provider-session owner), canonical candles/forming bar, on-demand history, market calendar, studies (`wasmi` sandbox), market scans, order-flow sweeps/tape, opt-in market recorder & replay | Zero Cargo deps on `crates/adapters/*`, `trading_runtime`, or `study_sdk`. Core `market_service/` stays provider-neutral. |
| `aeris_provider_spi` | Provider-neutral SPI contracts (`ProviderAuthAdapter`, descriptors, faults) | Leaf-domain deps only. |
| `aeris_market_providers` | Concrete provider plugin wiring & scan workers | Composition-root dep only (`apps/desktop`, `tools/aeris_probes`). |
| `aeris_trading_runtime` | Broker/practice accounts, `OrderBook`, orders, fills, positions, PnL, simulated execution, risk rules, order templates, trade copiers, `BrokerVenueRegistry`, SQLite store | Single owner thread; never depends on `market_runtime`, `platform_runtime`, or adapters. Production reads use `TradingStore` subscriptions + paged history, never `snapshot()`. |
| `aeris_account_runtime` | Mandatory Cognito PKCE auth, profile/avatar fetch, community Scripts API | No GPUI HTTP client; tests use injected vaults, never native vault. |
| `aeris_release_lifecycle` | Signed install, update, rollback, probation, launcher (`aeris_launcher`), release config | Only `apps/desktop` and `tools/release_packager` depend on it. |
| `aeris_contracts` | Persisted workspace protobuf schema (`messages.rs`) only | Only `apps/desktop` and `aeris_market_runtime` depend on it. |
| `aeris_platform_sys` / `aeris_platform_runtime` | Target FFI (`unsafe` isolated here), durable staged writes (`DurableContainer`), data-root isolation & instance lock, OS events | `unsafe_code = "forbid"` everywhere else (except `third_party/gpui_base` macOS bridges). |
| `apps/desktop` | GPUI presentation, `DesktopServices` (instance-owned trading/account/market/persistence/clock — no process-wide singletons), `LayoutLibrary`, bar replay session, workspace writer | Strictly provider-neutral (only `assets.rs` maps logo keys). Stores `ChartInterval`, never `SeriesCadence`. UI thread does zero blocking I/O; workers never mutate GPUI directly. |

Key durable & runtime invariants:
- **Never edit or reorder released migrations** (`trading_runtime/src/store/schema.rs` or `desktop/workspace_migrations.rs`), and keep retired protobuf tags/legacy tables tolerated on read.
- **Durable file replacement** goes through `platform_sys::fs` / `platform_runtime::DurableContainer` (never raw `fs::write` / `fs::rename` outside allowlisted sites).
- **Secret-bearing types** (`*Token*`, `*Secret*`, `*Password*`, `*Credential*`) never derive `Debug` or enter logs, source, chat, or CI.
- **Operating constraints:** Local-first — no Aeris server in the market-data, order, or account-state path; exchange data stays on the user's machine; user data is stored locally. Before shipping features that store, derive, or transmit exchange data, review against CME/Rithmic/broker licensing agreements and record reviewed policy versions in release notes.
- **Validation & probes** (`tools/aeris_probes`) run only on isolated `platform_runtime::data_root` paths with an exclusive lock — never touching production data roots, vault entries, or updates.

---

## UI, Design System, Localization & Charts

- **Design system:** `CSS.md` is the single source of truth; keep `CSS.md`, `crates/ui/design_system/platform.css`, and `crates/ui/design_system/src/lib.rs` in sync. Read `CSS.md` before UI work. Two themes: light (`:root`) and dark (`.dark`). Every color, radius, and border comes from tokens (`colors_come_from_tokens` forbids hardcoded hex/rgb in production UI).
- **Floating layers & menus:** All dropdowns, context menus, flyouts, and popovers derive from `popover_colors` / `popover_surface` (`apps/desktop/src/desktop/native_ui/theme.rs`) with `--radius-df` (4px) corners: light mode sits on `surface-primary` + `border-primary` (`hover-bg`/`active-bg`), dark mode sits on `surface-secondary` + `border-secondary` (`hover-bg-secondary`/`active-bg-secondary`). Buttons inside use `on_popover_surface`.
- **Typography:** Inter remains the base font. Desktop pages, buttons and tabs use Manrope, with tabular figures for numeric readouts. Use 400 (`Normal`) and 500 (`Emphasis`). Reserve Faculty Glyphic for the brand.
- **Localization:** `crates/localization` (`tr!`/`tr_count!`) owns all UI strings; all 10 languages stay key- and placeholder-identical to English. Only `apps/desktop/src/language.rs` sets the display language.
- **Aeris Charts:** Separate pinned Git dependency (`aeris_charts_*`); `crates/ui/chart_integration` is thin product glue only. Never re-implement chart rendering, interaction, drawings, or order-flow analytics in Terminal — add missing engine features in Aeris Charts first, push, then bump all `aeris_charts_*` revisions together without touching GPUI incidentally.
- **GPUI:** Pinned to one exact upstream `zed-industries/gpui` revision matching Aeris Charts (no fork, no `[patch]`). Upgrading GPUI is its own coordinated task (Aeris Charts first, then Terminal).

---

## Providers & local environment

- **Rithmic proto kit** stays outside Git: canonical local path `C:\rithmic_proto_kit\proto`, reached via ignored junction `rithmic_proto_kit` (backup: `C:\Users\devraj\Downloads\Aeris\RProtocolAPI.0.89.0.0\0.89.0.0`). The build script silently omits Rithmic when `rithmic_proto_kit/proto` is absent — confirm the junction resolves before any local build meant to include Rithmic.
- **Credentials** live only in the native OS vault; never commit, log, or print them. Respect provider concurrency/weight budgets (e.g., Hyperliquid's `budget.rs`).
- **Sibling website repo:** `C:\Users\devraj\Downloads\Softwares\aeris-website`. Keep website copy, auth (`https://auth.aeristerminal.com`), and Scripts API coordinated with desktop releases; preserve unrelated edits there.

---

## Rust conventions & verification

- Follow `clippy.toml` and `[workspace.lints.clippy]`: complexity `<= 15`, `<= 65` lines, `<= 6` params, nesting `<= 3`; use discriminated `enum`s over bool/coupled-`Option` soup; share canonical in-process types (no mirror DTOs); avoid `unwrap`/`expect` and `let _ =` in production; `todo!`/`unimplemented!`/`dbg!` are denied; any unavoidable suppression uses `#[expect(..., reason = "...")]`.
- Keep file/dir names `snake_case`, no `#[path]` in `apps/desktop/src`, and keep `tools/naming_check/ratchets.toml` ratcheted down whenever counts drop.
- Do not add stray markdown/planning files (`tools/naming_check` enforces exact `MARKDOWN_FILES` inventory) or unreferenced scripts under `tools/`. Update `crates/study_sdk/aeris_script.md` when Aeris Script or the Scripts API changes.
- **GPUI tests:** Hold `WindowCleanup` when opening desktop fixtures, unregister bridge wake listeners on drop, and use injected empty trading stores in GPUI interaction tests.

**Checks:**
```text
# Iterating
cargo check -p <crate> --locked
cargo test -p <crate> --locked
cargo clippy -p <crate> --all-targets --all-features --locked -- -D warnings

# Broad gates / pre-release
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo run -p aeris_naming_check
```

**Build hygiene:** Before desktop builds or verification batches, check `target/` size and run `cargo clean` only if `> 30 GB` (never while another Cargo process is running). Clean finished validation roots under `%LOCALAPPDATA%\Temp\aeris_validation\`.

---

## Release workflow

- **Standard release ("release the new version"):**
  1. Confirm `main` is clean and pushed.
  2. Bump `[workspace.package] version` (minor for user-visible features, patch for fixes) and run `cargo update --workspace --offline`.
  3. Add the version entry to `RELEASES.md`, commit `feat(release): release <version>`, push, and wait for CI.
  4. Run `macos_preview.yml` and `windows_preview.yml` with `-f rithmic_kit=true`; verify smoke tests and Windows checksum.
  5. Download `Aeris-Terminal-<version>.dmg` (`aeris-terminal-rithmic-macos-arm64-preview`) and `Aeris-Terminal-Setup-<version>.exe` (`aeris-terminal-rithmic-windows-x64-preview`). Public filenames carry only product + semantic version (never provider names or "preview").
  6. From the sibling website repo, run `bun run publish:desktop -- <dmg> <setup exe>`, then verify `https://aeristerminal.com/downloads/latest.json` and artifact hashes.
- **Signed auto-update Windows builds (maintainer machine only, never CI):** Built via `tools/release/publish_update.ps1` (`-Channel staging|production`, `-Publish`), using AWS KMS (`alias/aeris-release-signing`) and `tools/windows/aeris_setup.iss`. Never set `AERIS_RELEASE_*` variables in CI workflows.
- **User log paths:** `~/Library/Application Support/Aeris/logs/aeris.log` (macOS) / `%LOCALAPPDATA%\Aeris\logs\aeris.log` (Windows).

---

## Business outreach CRM

Outreach to prop firms, brokers, and providers lives in self-hosted Twenty CRM on the maintainer's machine — never commit contact names, emails, keys, or deal notes to this repo.

- **Endpoint & auth:** Docker project `twenty` in `C:\Users\devraj\twenty-crm` at `http://localhost:4747/rest/` (bound to `127.0.0.1` + `[::1]`; rate limit 100 req/60s); bearer key in `C:\Users\devraj\twenty-crm\api_key.txt` (never print or log).
- **Model:** Company (`companyType`) + Person + one Opportunity named after the firm (chart-engine deals end in ` - Chart engine`) with custom fields `aerisRole`, `fit`, `fitReason`, `outreachStatus`, `priority`, `platforms`, `sentAs`, `firstContactAt`, `lastActivityAt`, `whatHappened`, `nextAction`, and standard `amount`.
- **Rules:** Update the matching Opportunity in the same task after any outreach/reply; `Supported in Aeris` is only for approved working connections (Rithmic); email only addresses confirmed on the firm's site or an existing thread; never claim unverified live routing or performance.

---

## Delivery

Report exactly what changed, what was verified (and how), and anything still requiring maintainer-only credentials or manual visual confirmation. Never present an untested assumption as complete.
