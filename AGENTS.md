# AGENTS.md

Instructions for coding agents working in the Aeris native repository.

Aeris is a local-first Rust/GPUI trading terminal. The desktop is the single application process.
In-process `market_runtime` and `account_runtime` own provider sessions, canonical market/account state,
and bounded background work; GPUI owns presentation scheduling only. A secondary local market process must not return.

Aeris is in production. It has shipped publicly for Windows x64 and macOS Apple silicon since 1.0.0
(2026-10-25) through `https://aeristerminal.com/download/`; `RELEASES.md` records every version.
Real users run it with their own data.
Treat every change as a change to a shipped product: durable state written by any released version
must keep opening and migrating, and a user-visible capability ships only when it works on the
installed app. What the website (`https://aeristerminal.com/`, sibling repository) says Aeris can do
must match what the current release does; when a change adds, removes or limits a user-visible
capability, update the website copy in the same coordinated task.

## Non-negotiable core principles

Every change must satisfy all five principles below. They are mandatory acceptance criteria for
features, fixes, refactors, dependency upgrades, tests, tooling, and releases. Never compromise them
for speed, convenience, a temporary workaround, or a passing check.

1. **Proper architecture:** Keep behavior and state at their authoritative ownership boundary.
   Preserve dependency direction, single ownership, and every architecture invariant in this file
   and `tools/naming_check`. Never bypass the owner with duplicate state or parallel implementations.
2. **Clean code:** Use clear names, cohesive responsibilities, explicit errors, and the smallest
   complete implementation. Remove superseded code when replacing it; do not leave dead paths,
   speculative abstractions, or lint suppressions that hide defects.
3. **Scalable:** Keep work, memory, queues, caches, and retries bounded. Share provider sessions and
   canonical state, handle overload and cancellation explicitly, and verify relevant workloads.
   Never claim scalability or performance that has not been measured.
4. **Maintainable:** Make ownership, interfaces, data flow, and failure behavior easy to understand
   and test. Reuse existing boundaries and shared definitions; avoid hidden coupling and changes
   that require unrelated components to know implementation details.
5. **Built for the long run:** Preserve correctness, durable state, recovery, compatibility, and
   reproducible verification across restarts, upgrades, and sustained use. Prefer durable fixes at
   the responsible component over shortcuts that transfer complexity or risk to future work.

Evaluate every proposed implementation against all five principles before editing and again before
delivery. If an approach violates any principle, revise the approach; do not weaken the principle or
its checks. Existing violations are not permission to introduce or extend them. Report unresolved
violations and missing verification explicitly, and never describe them as satisfied or complete.

## Branch and Git workflow

- Work on `main` only. Do not create, switch to, or leave work on feature/continuity/scratch branches
  unless the maintainer explicitly requests a branch for that task.
- Start every task with `git status --short --branch` and confirm the repo is on `main`.
- Preserve unrelated work already present in the worktree. Never reset, checkout over, stash, or
  delete changes you do not own.
- Prefer one coherent implementation batch. Commit only after the relevant checks pass.
- Use the existing `type(scope): outcome` commit style and push verified work directly to `origin/main`.
- Never add agent or harness attribution to commits (no `Co-authored-by`, `Generated-by`, or mentions of Droid, Claude, Cursor, or any other coding agent in commit messages or trailers).
- Never force-push or use destructive Git commands.

## How to work

1. Read the real call path before editing. Identify the component that owns the behavior.
2. Make the smallest complete fix at that ownership boundary. Do not add duplicate state,
   compatibility layers, speculative abstractions, or extra services to avoid changing the owner.
3. Reuse existing code, `std`, platform facilities, and pinned dependencies before adding anything.
4. Add deterministic regression coverage for concrete bugs when practical.
5. Run focused checks while iterating, then broader gates before delivery or release.
6. For behavior that depends on persistence, provider lifecycle, rendering, updates, or the installed
   app, exercise the real path; compilation alone is not proof.
7. Edit files with the agent's native file tools (read, edit, write) so every change is a visible,
   reviewable diff. Do not write Python, `sed`, heredoc, or other scripts to modify source files.
   A script is allowed only for a genuinely bulk mechanical change that native tools cannot do
   practically; say so before running it, and make it fail when any intended replacement does not apply.

## Architecture invariants

- `MarketEngine` is the single market-demand owner inside `market_runtime`. Provider sessions are
  created and owned only by that in-process runtime; never create a session/runtime per chart or UI surface.
- Provider-neutral Service Provider Interface (SPI) contracts live in `aeris_provider_spi`
  (`ProviderAuthAdapter`, `PendingAgreement`, `ConnectionId`, `CredentialSource`,
  `ResolvedProviderInstrument`, `HistoryInstrument`, `ProviderFault`, and presentation descriptors)
  and depend only on leaf domain crates, never on `aeris_contracts`, `market_runtime`, or
  `trading_runtime`. `crates/market_runtime` has zero Cargo dependencies on any `crates/adapters/*`
  crate and exposes `aeris_market_runtime::plugin` + `MarketService::builder()` (`MarketServiceBuilder`)
  for registering market providers, `ProviderAuthAdapter`s (`ProviderAuthRegistry`), and
  `BrokerVenueRunner`s (`BrokerVenueRunnerRegistry`). Concrete built-in provider plugins and
  realtime/scan workers live in the thin composition crate `crates/market_providers`
  (`aeris_market_providers`, `CrateLayer::ProviderComposition`), which only composition roots
  (`apps/desktop`, `tools/aeris_probes`) may depend on. Core `market_service/` modules
  (`broker_venue.rs`, `calendar/mod.rs`, `coordinator.rs`, `coordinator/*`, `error.rs`,
  `history.rs`, `order_book.rs`, `provider_auth.rs`, `realtime.rs`) stay provider-neutral, and
  both rules are enforced by `tools/naming_check`.
- `BrokerVenueRegistry` in `trading_runtime` owns bounded multi-venue broker attachments keyed by
  `(VenueId, ConnectionId)` (`attach_broker_venue_for`); `aeris_trading::venue` owns the neutral
  `VenueSession` / `BrokerVenueLink` contract, and concrete venue drivers live inside their
  respective adapter crates (e.g. `crates/adapters/rithmic_protocol/src/venue/`). Legacy single-login
  vault entries migrate transparently to `DEFAULT_CONNECTION_ID`.
- Instrument quote interests and series interests share `MarketEngine`'s one bounded
  `DataLeaseRegistry`; do not add a second market-demand owner for trading or alerts.
  Provider-neutral feed contracts live in `aeris_trading::market` and depend only on
  `aeris_instruments`; `market_runtime::engine` may depend on `aeris_instruments` but never on
  `aeris_trading` or a provider adapter.
- `trading_runtime` is the single in-process owner of broker accounts, orders, order events, fills,
  positions, PnL, simulated execution and the embedded user-record store. The desktop holds command/view
  handles only; `account_runtime`, charts and UI surfaces never own or duplicate broker trading state.
- The desktop never constructs `SimulatedMarketObservation` or relays order-book prices for execution.
  `trading_runtime` consumes the market feed through its bounded inbox and its owner `QuoteBook`;
  desktop trading actions identify instruments and explicit order instructions, never authoritative quotes.
- Production `TradingService` has one owner-priced entry per placement and modification kind.
  It stamps instructions from the current verified owner quote; no public caller-priced
  duplicate or public direct market-observation command is allowed. In-crate legacy
  characterization tests may use only a `#[cfg(test)]` crate-private caller-priced seam.
- Simulated order admission and fills use the trading owner's verified session and current-generation Live quote.
  Crypto quotes may be at most 10 seconds old and other classes at most 60 seconds old by default;
  owner-local `eligible_after` fences resting orders after acceptance and across process restarts,
  and the fence on a restored order never compares provider generations across processes.
- Practice-account admission has its own 10,000-account bound; keep this value so stores
  written by released versions continue opening.
- Recurring contract-hour session projection lives in `aeris_instruments::calendar::weekly_hours`;
  market status, trading DAY recovery and the chart's session-profile trading days
  (`MarketService::trading_sessions`) use that one IANA-zone/DST calculation. A historical
  DAY deadline is derived only from a verified route and the acceptance-time open session;
  unresolved legacy rows stay non-executable rather than receiving a guessed deadline.
- The trading service has one named owner thread whose loop is in `service/owner.rs`; it waits for bounded commands
  or a due deadline and drives synchronous `TradingCore::handle`, `on_market`, and `on_timer`.
  Only service handles retain the command sender. Feed and venue inboxes and subscriptions
  use weak references so the last service drop disconnects the owner even if a listener survives.
  Normal application shutdown still waits for the explicit checkpoint and join.
- Desktop trading command handles come from the instance's `DesktopServices`, not a
  process-wide `TRADING_SERVICE` or `trading::handle()`/`trading::install()` lookup.
- Desktop trading command feedback belongs to the instance's `DesktopServices`; command
  writers and pane readers use its shared handle, never a process-global
  `TRADING_FEEDBACK` or `trading::latest_feedback()` lookup.
- Desktop pane command feedback reserves one of 64 in-flight or undrained
  request slots before the trading owner call. A full map refuses the command
  with one notice and no owner call. Completed requests use a pane-lifetime
  marker so a retired pane's result reaches the notice center, never a
  replacement pane that inherited its layout identifier.
- Pane trading notifications follow displayed dependencies: account balance,
  P&L and risk changes notify every pane selecting that account, even on
  another instrument; instrument-level changes notify only matching selections.
  Other accounts are not notified. Truly global trading notices use a bounded
  64-entry FIFO, dropping oldest with one counted loss notice per drain.
- The toaster owns the session's in-memory notification history
  (`notification_feed.rs`, newest 50 announcements with an unread count): fills, order and
  workflow notices, triggered price alerts and `UserNotice`s are recorded when announced,
  even with no pane to show the toast; chart conditions are not. The panel rail's bell opens
  it in the notifications popover, which also lists triggered and running price alerts of
  every tab and pane. Alerts stay owned by their pane: the popover's remove action calls that
  pane's `delete_price_alert`, and the create dialog no longer lists or removes alerts.
- Desktop trading instruction and pane alert timestamps use the instance's
  `DesktopServices` clock; do not restore `trading::now()` or a process-global
  desktop clock.
- Desktop account clients and refresh quiesce use the instance's `DesktopServices` account
  owner; no process-wide `DesktopAccount::shared()` or account-service singleton lookup.
- Desktop market consumers, bridge wakes and shutdown use the instance's `DesktopServices` market
  owner; no process-wide market runtime or `shared_market_runtime()` lookup.
- Desktop workspace persistence paths come from the instance's `DesktopServices` persistence
  owner, and chart chrome is one `WorkspaceState` section saved through the window's one
  workspace writer; the legacy chart-chrome file is read-only fold input to the migration
  chain and is never written again. The writer thread owns the restored document in memory:
  UI section updates arrive tagged with their layout generation, the writer replaces those
  sections and saves, and a save never re-reads the file (no read-modify-write). The
  readiness gate runs the full decode + migration + sanitize path as a write-free dry run.
  No separate chart-chrome writer, save receipt, process-global chart-chrome save state or
  implicit process-wide workspace path lookup may return.
- Saved layouts are owned by the desktop `LayoutLibrary` (bounded at 100; creating past the
  bound is refused, never evicts a user layout). Every workspace tab shows one saved layout, and
  a layout's chart drawings are persisted per `(pane_id, provider, instrument_id)` in
  `LayoutDrawings` (with legacy `pane_id == 0` read-only fallback on initial load). Each pane
  publishes its committed edits under its own `pane_id` and restores only its own saved drawings
  on load or symbol switch; separate panes never mirror drawings onto each other, even on the
  same symbol. A layout with autosave off changes only on an explicit save and reopens at its
  last saved version after a restart.
- Hiding every drawing at once is the engine's view switch (`set_drawings_hidden`), not a drawing
  edit: it never enters the layout's drawings or undo history. The desktop keeps the one choice in
  the chart chrome (`drawings_hidden`, off for documents written before it existed) and applies it
  to every pane and every chart built later. Arming a drawing tool shows drawings in the engine,
  so the desktop reads the chart back after arming instead of mirroring that rule.
- Chart sync belongs to the workspace tab (`WorkspaceTabState::chart_sync`, saved with its
  layout): the layout menu switches symbol, timeframe, crosshair and time sync on and off one by
  one, and `TerminalApp::synchronize_linked_charts` relays each change a user made in one pane
  to the other panes of that tab only. Panes keep no link state; a pane's legacy link group is
  read once by the sanitizer to derive its tab's sync and then cleared. Aeris Charts publishes
  the crosshair and time range from user input and owns how a linked crosshair is drawn; chart
  integration only names each chart's instrument as its sync price key, so a pane on another
  symbol shows the linked time line without a price.
- Trading orders and their client, broker, open-scope and executable indexes are owned together by
  `book::OrderBook`; inserts, status replacements and removals must update those indexes through that owner.
- Simulated fill price and quantity policies belong only to `trading_runtime::execution`;
  the current `TouchPrice` and `TouchLiquidity` implementations use the touch and full order quantity.
- Bar replay trading is one isolated in-memory `trading_runtime::BarReplayTrading` session per
  replaying pane (`desktop/bar_replay_trading.rs`), built on the chart instrument's registered
  terms. It fills only against the bars the chart's replay reveals, through the `execution` touch
  policies and the owner's position and P&L math, and never reaches the trading owner, an account,
  a venue or the store. While a chart replays, every order entry on it trades that session, decided
  at the click or key rather than at render: chart orders and drawings, the trade bar, the order
  ticket (resting prices measured from the newest revealed close, its bracket or a selected
  single-target order template without trailing stop, any other template refused, Cancel and Flat) and
  the buy, sell, cancel-all and flatten shortcuts (a confirmation answered after replay started or
  ended is refused); only the kill switch still locks the accounts, and the live order-book ladder
  refuses clicks. The chart and ticket show the session in place of the account; the session ends
  with the replay and resets with a notice when replay steps back before its newest trade or
  changes instrument. A timeframe or symbol switch carries the engine's `ChartReplaySession` to the rebuilt chart at the same clock;
  history that starts after the clock is requested through the reported chart viewport, and the
  runtime's `MarketDemandErrorScope::HistoryStart` (no older history exists) moves replay to the
  earliest bar with a notice.
- Broker order submissions and transitions reserve capacity in the bounded venue request queue before
  committing their SQLite facts; the relay sees the request only after a successful commit. A full
  or disconnected queue rejects without a database write or compensating undo.
- Trading owner timestamps come from the injected `trading_runtime::clock::Clock`, with wall time clamped
  monotonically per process. Direct system time in trading production code belongs only in `SystemClock`.
- Symbol, timeframe, viewport, tab, and layout changes must not tear down a healthy provider session.
- `market_runtime` is the single owner that merges on-demand history and live state. Preserve one
  canonical forming candle, contiguous completed history, exact generation fencing, and explicit recovery.
- Retired clients, generations, selections, sessions, and publications must never mutate current state.
- `desktop_market_fences_stay_in_accept` scans desktop production for epoch/generation
  comparisons. Pane selection and publication acceptance belongs to `ChartPaneController`;
  unrelated release, app-command and receipt comparisons have exact reasoned, count-checked
  exceptions in `tools/naming_check`. An added comparison or a stale exception fails the gate.
  Failed pane replacements re-adopt the prior instrument and interval through the controller's
  restore target, not a provider-named workspace field. The independent market-summary worker
  checks its initial descriptor generation separately, at the exact reasoned `desktop.rs` exception.
  The pane mailbox (`market_worker/pane_projection_queue.rs`) drops a queued order-book image,
  study output or trade-tape update when a newer image of the same consumer, generation and
  epoch replaces it (a tape `Reset` replaces any queued tape update; an `Append` never does), and
  never one carrying a recovery request. `supersedes_market_publication` in `market_worker.rs`
  owns that key at its counted exception; it never accepts or rejects a publication.
- Production queues, caches, retries, and background work remain bounded with explicit overflow and
  cancellation behavior.
- The desktop must stay provider-neutral. It does not own provider adapters, storage implementations,
  or canonical candle state.
- Desktop provider identities are opaque runtime IDs looked up in
  `aeris_market_providers::published_provider_descriptors()` and
  `aeris_market_providers::built_in_provider_presentations()`. The composition test
  `every_registered_provider_has_a_complete_published_descriptor` covers every registration;
  `tools/naming_check` rejects a desktop production `enum TerminalProvider` or
  `FALLBACK_TERMINAL_PROVIDER`. Only descriptors with `symbol_browser` enabled enter the
  symbol menu. An unregistered stored provider shows `UnsupportedProvider`, never another
  provider's market.
- `desktop_source_is_provider_neutral` scans production desktop and chart-integration Rust source
  for provider names and provider-specific ID formats; `Logarithmic` and `logarithm` are not
  provider identities. Exact fixture module paths compiled only under `cfg(test)` or
  `cfg(any(test, feature = "diagnostics"))` are outside the production scan, and the rule
  checks their gated declarations; moving the same identity to an ungated path fails.
  The only exception is the `assets.rs` logo mapping in `tools/naming_check`;
  no desktop provider logic may gain an exception. Replay conversion and chart legend projection
  use the bound instrument descriptor and published provider name.
  The bridge files `market_worker.rs`, `engine_market_worker.rs` and its `runtime.rs`
  need no provider-identity exceptions; the deleted connection shell
  has no exception either. The final production exception is the logo mapping in `assets.rs`.
- Provider attribution marks and About notice lines come from published presentation
  descriptors only while the matching provider session is held, including recovery.
  Only `assets.rs` maps their logo keys to bundled light/dark artwork. Broker
  ticket venue names come from the matching broker venue's provider presentation.
- A fresh workspace persists one chart pane without a provider or instrument.
  The bridge sends `InstrumentRequest::Default`, adopts the runtime's resolved
  selection, and shows "Choose an instrument" without losing the workspace
  when the runtime has no default. Explicit saved instruments restore as
  `InstrumentRequest::Ref`; wire fields retain their existing numbers.
  `desktop_control_flow_does_not_match_display_text` rejects desktop
  production `if`/`match` conditions comparing known notice literals and
  message constants with `starts_with`, `contains` or `==`. Use typed outcomes
  rather than branching on display text.
- `FixtureMarketWorker` lives only under `apps/desktop/src/test_support/`; the module is
  compiled only for tests or the explicit `diagnostics` feature. Default desktop builds cannot
  construct fixture market publications. The diagnostic conformance command is gated likewise.
- The embedded demo replay (`aeris_chart_integration::feed::EmbeddedReplaySource`) and the demo chart
  constructor (`AerisChartView::new` and `Default`) compile only for tests or the `test-support`
  feature of `aeris_chart_integration`. Only dev-dependencies and the desktop `diagnostics` feature
  may enable that feature; `embedded_demo_replay_is_test_support_only` checks every workspace manifest.
- The desktop stores `ChartInterval` and must not construct `SeriesCadence`; interval-to-cadence mapping
  belongs to `market_runtime`.
- `aeris_localization` (`crates/localization`, a leaf crate) owns every translated user-interface
  string. Catalogs under `catalog/<language>/<area>.lang` compile into typed keys: English is the
  reference and every other language must carry exactly its areas and keys with the same `{name}`
  placeholders and the plural categories its grammar needs, or the build fails. Surfaces read text
  through `tr!`/`tr_count!` in the process display language; only `apps/desktop/src/language.rs`
  may call `aeris_localization::set_language`, applying the `LanguagePreference` persisted in the
  workspace chrome section (`system` follows the operating system; a language code pins it; unknown
  identifiers follow the system). `display_language_is_set_only_by_the_language_owner` in
  `tools/naming_check` enforces the single owner. The display languages are the
  `aeris_localization::Language` variants (English, German, Spanish, French, Brazilian Portuguese,
  Russian, Hindi, Simplified Chinese, Japanese, Korean), each with its CLDR plural rule; the
  profile menu's Language dropdown lists System plus each language under its own name, and the
  chart engine follows the same language through `engine_bridge::chart_language`. The platform
  face is the bundled static Inter font (400, 500, 700 and 800) and numbers use the bundled Manrope
  variable font (weights 200–800) with tabular figures; both cover Latin and Cyrillic;
  Devanagari, Chinese, Japanese and Korean glyphs come from the operating system's font fallback
  (DirectWrite, Core Text), so no CJK or Indic font is bundled. Faculty Glyphic stays brand-only.
  Prices and quantities keep the exchange's number format in every language.
- Studies and Aeris Script (`crates/study_sdk/aeris_script.md` is the reference): the Study Runtime
  in `market_runtime` (`study.rs`, `market_service/coordinator/studies.rs`) is the one calculation
  owner, and a study's dependencies become leases in `MarketEngine`'s one demand registry; a study
  never opens a provider session or keeps canonical market or account state. Aeris-owned and
  reviewed studies are statically linked through the product allowlist in
  `apps/desktop/src/desktop/study_packages.rs`. User scripts are never loaded as native code: they
  compile on the user's machine to `wasm32-unknown-unknown` and run in `wasmi` through
  `SandboxedStudyRegistry`, which rejects any module that imports a host or WASI function and runs
  each call under fuel, deadline and memory limits. A failed build keeps the last working
  artifact, and a failed or panicking run commits no state, output, drawing or alert. Scene
  objects use study-local identities, never Aeris Charts or GPUI handles. The Scripts API
  (`crates/account_runtime/src/community_scripts.rs`, backend in the website repository) stores and
  serves source only and never compiles or runs it; every install is checked against its SHA-256
  and compiled locally. A script's `official` mark is derived by the server from its configured
  official publisher IDs on every read; the desktop shows the Aeris chip only from that field.
- Market history is loaded on demand and bounded; do not restore market-history persistence or a
  second desktop-owned market-state model. The one exception is the opt-in market recorder
  (`market_service/recording/`): off by default, it records only live trades, quotes and
  aggregate depth for at most `MAXIMUM_RECORDED_INSTRUMENTS` (16) user-chosen instruments while
  they stream for other demand, never order levels. The coordinator tap forwards accepted events
  to the one `aeris-market-recorder` thread through a bounded `try_send` queue (4,096 events,
  8 MiB in flight) and counts every drop, which the writer marks with a gap frame. Files live
  only under the data root's `recordings` directory as checksummed framed segments (32 MiB
  rotation) carrying instrument scales and provenance; the total stays under the user's cap
  (default 2 GiB, 256 MiB to 64 GiB) by evicting the oldest segments first. A writer never
  appends to an existing segment, and a torn or corrupt tail is detected by frame length and
  checksum and ignored by the decoder. Each instrument's index is written through
  `write_file_durably`, and the user can delete one instrument's recordings or all of them.
  Recordings never feed a live provider's charts, history or canonical series; only replay reads
  them. Replay (`recording/reader.rs`, `recording/replay.rs`) is one registered local source
  (`ConnectMethod::Local`: no symbol menu entry, connection row or provider artwork).
  `MarketService::open_recording_replay` opens at most `MAXIMUM_RECORDING_REPLAYS` (4) recorded
  sessions, each read sequentially through a bounded cursor (1,024 decoded events ahead of its
  clock, one frame payload at a time) on the `aeris-recording-replay` worker and paced by its own
  clock (play, pause, 1x to 100x, seek, ended at the last event). Events and the history built from
  the recorded trades up to the clock pass through the coordinator under the replay's own
  instrument and epochs, never the recorded provider's; a seek starts a new source session whose
  epoch drops everything queued before it. A missing, evicted or damaged segment is a counted gap;
  replay writes nothing, and a replay instrument carries no contract terms, so trading never admits
  it. The desktop opens a replay from the Market recording dialog onto the active pane
  (`desktop/recording_replay.rs`), which holds it only while the pane shows it and restores the
  previous instrument on close. That pane refuses every order entry at the click or key (chart,
  ticket, quantity, ladder and the trading shortcuts; only the kill switch still locks the
  accounts) and cannot start bar replay; symbol sync never relays the replay to another pane, the
  replay's drawings stay out of the layout's drawing set, and the pane is saved with its previous
  instrument, never the replay.
  `market_history_is_on_demand_and_nonpersistent` counts every file mutation in
  `market_runtime` production source and allows only the exact reasoned recorder sites in
  `writer.rs` and `store.rs`. The desktop keeps only the user's choice
  (`desktop/market_recording.rs`, the profile menu's Market recording dialog) in
  `WorkspaceState.market_recording` (tag 25); a document without it records nothing and keeps
  its bytes, and the runtime never persists the choice.
- `aeris_contracts` holds only the persisted workspace schema: the prost messages in
  `messages.rs`, including the `InstallProviderInstrument` and `SeriesKey` identities a saved
  pane stores. In-process catalog, status and provider-presentation types belong to
  `market_runtime` (`catalog.rs`, `status.rs`, `provider_presentation.rs`) and account views to
  `account_runtime::view`. Only the desktop and `market_runtime` may depend on `contracts`;
  `contracts_hold_only_the_persisted_workspace_schema` checks the files, the prost derives and
  every manifest.
- Do not restore `apps/engine`, `local_engine_client`, a secondary market process, local process transport, or market autostart.
- UI-thread code performs no blocking network, disk, process, or shutdown work. Background workers do
  not mutate GPUI state directly.
- `unsafe` is isolated to target-specific FFI under `crates/platform_sys/src/windows/` and
  `crates/platform_sys/src/macos/`, whose blocks require documented, single-operation safety
  justifications. Every other crate inherits the workspace `unsafe_code = "forbid"`; only
  `platform_sys` may lower it in its manifest. The one exception is the pinned GPUI component
  base `third_party/gpui_base` (a workspace member with its own `unsafe_code = "deny"` and
  `clippy::all` lints), whose macOS Objective-C bridges `src/macos_accessibility.rs` and
  `src/input/base/native.rs` alone allow it. `platform_runtime` keeps the safe event streams
  over the `platform_sys` power, network and session-shutdown registrations.
- `platform_sys` is a leaf crate. Only `platform_runtime`, `trading_runtime`, and `observability`
  may depend on it directly.
- Normal and build dependencies follow the layer order that
  `crate_dependencies_follow_the_direction_rules` reads from every `Cargo.toml`. Leaf crates
  depend on no workspace crate; the domain crate only on leaf and domain crates; platform crates
  and adapters only on leaf, domain and platform crates; runtimes also on adapters and runtimes;
  presentation crates (`chart_integration`, `terminal_ui`) never on a runtime or
  adapter; and nothing depends on a composition root (`desktop`, `aeris_probes`,
  `release_packager`, `naming_check`). Every workspace package needs a layer there.
  `trading_runtime` never depends on `market_runtime`, `platform_runtime` or an
  adapter; `market_runtime` never depends on `trading_runtime` or `study_sdk`; only a composition
  root depends on both runtimes; and `rusqlite` belongs to `trading_runtime` plus the probes'
  read-only store check. `study_sdk -> market_runtime` is the accepted published-API facade.
- `release_lifecycle` (`crates/release_lifecycle`) owns the signed install, update, rollback and
  uninstall lifecycle, release delivery plans, rollout policy, the compiled release identity, the
  release origin layout (`origin_layout.rs`, shared with the packager) and the launcher
  (`launcher.rs`, run by the thin stable `aeris_launcher` binary). The launcher reads the origin
  only through the `ReleaseSource` seam (`HttpsReleaseSource` in production); `platform_runtime`
  carries none of it and no `ed25519-dalek`,
  `same-file` or `sysinfo`. Only the desktop and `tools/release_packager` may depend on
  it. The manifest and block-plan signers and their `UnsignedReleaseManifest` and `UnsignedBlockPlan`
  (which hold the exact signing message until a signature is attached) compile only under
  `cfg(test)` or its `producer` feature,
  which only `tools/release_packager` and the crate's own dev-dependency (for the launcher tests)
  enable. `platform_runtime::data_root` owns the owned-root safety check and legacy data-root
  migration that the lifecycle reuses. The launcher parses its command before loading the release
  verifying key: `--launcher-identity`, `--remove-application` and `--remove-all-local-data` never
  load it, and `ReleaseUninstaller` holds no key. The lifecycle installer (`tools/windows/aeris_setup.iss`)
  asks once before uninstalling, with "Remove my Aeris data" unchecked: the installed-apps
  uninstall command it registers is `/SILENT /INTERACTIVE`, which skips Inno's own confirmation
  box but still shows that choice. By default (and always for a silent uninstall without
  `/INTERACTIVE`) it runs `--remove-application`, which keeps every data, cache, log and legacy
  root and vault entry; only a ticked box or a pending full uninstall runs
  `--remove-all-local-data`. It carries no Axiusflow cleanup. Its launcher `--install` runs in the
  last file's `AfterInstall`, before any shortcut or registry entry. Inno Setup discards
  exceptions raised there and cannot roll back from it, so a failed install restores the launcher
  Setup replaced, skips the shortcuts and launch entry (`Check: BundledReleaseActive`) and exits
  with the custom code 20; a failed upgrade of a direct 1.x installation keeps its
  `aeris_desktop.exe` and 1.x shortcuts. The shortcuts share the 1.x names and point at the launcher. The desktop spawns launcher promotion only on a plain start of
  an installed release (install generation above 0) and reaps that child. While a retained
  known-good release exists, a release generation stays on probation until a desktop it started
  records the install-root `.startup-complete.json` marker (generation, release identity, process
  ID; written off the UI thread once its first sign-in or workspace window opens, never on a
  validation root). The launcher waits up to 60 seconds for its own child's marker; an
  unsuccessful exit or no marker in time (the child is stopped) quarantines the release and rolls
  back. A marker for the active generation from an earlier launch ends probation; the launcher test
  `probation_ends_on_the_child_marker_an_exit_or_the_bound` covers that bound. The launcher waits on and
  detects processes through `platform_sys::process` (re-exported by `platform_runtime`), never
  sysinfo, and uninstall renames the running launcher to `aeris_launcher.retired-<pid>` beside the
  install root; later launcher starts and the uninstaller delete it by that exact name, never
  through a generated batch file. An update runs readiness on a copy of the user's data and
  journals `ReadinessPassed` before the active pointer moves, so recovery never runs candidate
  code; recovery also moves entries no release record owns into `orphaned/<ms>/` (newest 8
  batches kept). The `--update-and-restart` helper audits the active release once and checks the
  prepared release and the current channel offer before it prints READY; after READY it only
  waits for COMMIT and the desktop's exit. The desktop waits for READY up to
  `UPDATE_RESTART_VERIFICATION_TIMEOUT` (2 minutes). The launcher's `RestartHandshake` seam tests
  (`restart_verifies_everything_before_ready_then_only_waits` and its siblings) prove that order.
- `tools/release_packager` (`aeris_release_packager`) packages one signed release into an
  origin-shaped output tree (payload executables, rollback-compatibility data, signed manifest and,
  against a predecessor, a signed block plan), writes the channel pointer and prints the Inno Setup
  defines. It signs through one `ReleaseSigner`: an Ed25519 key read only from a key file through
  `read_signing_key` (zeroized), never the environment, standard input or the command line, or
  the AWS KMS key named by `--kms-key <key ARN>` (`alias/aeris-release-signing` in the website's
  `AerisReleases` stack), whose private half never leaves KMS. Its only process is `aws kms`
  (`get-public-key`, `sign` with `ED25519_SHA_512` over the raw message) in `signer.rs`, and
  every KMS signature is verified against the key before use. It has no network dependency and
  publishes nothing; `tools/naming_check` enforces this. The rollback-compatibility data
  records the payload's `max_store_schema` (`aeris_trading_runtime::SCHEMA_VERSION`). Before a
  crash rollback the launcher reads the live trading store's `user_version` from its SQLite header
  (a write-ahead log holding frames counts as the failed release's schema) and leaves the failed
  release active instead of restoring one that cannot open that store. Its `lifecycle_e2e` test runs
  `run_launcher` against a local `DirectorySource` through install, update, readiness rejection,
  block-plan delivery, activation, probation, crash and hang rollback, quarantine and a rollback
  refused past a migrated store. The installed desktop and launcher
  there are copies of the `aeris_lifecycle_fixture` binary; never copy a test executable into a
  release, because antivirus heuristics quarantine a program that copies and runs its own image.
- The release packaging variables (`AERIS_RELEASE_VERIFYING_KEY`, `AERIS_RELEASE_BASE_URL`,
  `AERIS_BOOTSTRAP_MIN_GENERATION`, `AERIS_RELEASE_IDENTITY`, `AERIS_INSTALL_GENERATION` and the
  optional, Windows-only `AERIS_AUTHENTICODE_CERT_SHA1`) are read only by
  `crates/release_lifecycle/build.rs`, which validates them with `release_config_rules.rs` and
  generates the static behind `release_lifecycle::release_config()`. None set is a development
  build; any set requires every other one valid, or the build fails. Code reads the
  configuration through `release_config()`, never `option_env!`, and no workflow may set them.
  Releases ship without Authenticode until a code-signing certificate exists: a Windows release
  without the thumbprint audits installed executables by their signed manifest digests alone (as
  macOS does), and `verify_windows_publisher_signature` fails closed, so a stable launcher that
  differs from the active release is not trusted. With the thumbprint set, Windows Authenticode
  audits call `platform_sys::trust::verify_publisher` (in-process `WinVerifyTrust` on the
  embedded signature, the configured signer SHA-1 and a timestamp countersignature; no revocation
  check or network fetch), never a spawned PowerShell.
- Secret-bearing types whose names contain `Token`, `Secret`, `Password`, or `Credential` must not
  derive `Debug`, and those values must not use debug formatting. Only the exact reviewed,
  non-secret or transitively redacting wrappers in `tools/naming_check` are exceptions.
- Durable file replacement is owned by `platform_sys::fs`: staging uses a unique temporary in the
  destination directory, synchronizes file contents before replacement, and synchronizes the
  parent directory on Unix. Production code must use this writer instead of raw `fs::write` or
  `fs::rename` except at the exact move/build/platform implementation sites allowlisted by
  `tools/naming_check`. Do not add another atomic-file FFI implementation.
- The workspace file (`workspace-state.pb`) persists only through
  `platform_runtime::DurableContainer`, the one container implementation, built on
  `StagedFile`: `magic | envelope_version | schema_version | len | sha256 | payload` with a
  12 MB payload bound. A write first copies a valid current file to `<name>.bak`; loads try
  the primary, then at most four exact staged temporaries newer than the backup (from a
  bounded 1,024-entry directory scan), then the backup. A recovering load moves an unusable
  primary to `<name>.corrupt-1`, keeping the newest three; the readiness gate inspects
  read-only. The magic starts with NUL, which no released payload (protobuf, `key=value`
  text) can, so a file without it opens unchanged as a legacy payload and is enveloped on the
  next save. Workspace documents migrate through the ordered chain in
  `desktop/workspace_migrations.rs`: the legacy `workspace-state.frame` is document schema 0,
  a released 1.x build's bare payload carries its document schema in the payload
  `schema_revision` (never past 2, so a bare payload past that is rejected as
  unrecognizable), and the envelope schema is authoritative once present. The chain runs
  before the sanitizer on every load and is persisted at the first current-schema write,
  which preserves the pre-migration payload as `workspace-state.pb.pre-v3` exactly once (the
  one raw `fs::write` allowlist entry in `local_state.rs`) and keeps the frame file. The
  schema 4 step folds the legacy chart-chrome `key=value` file into the document's
  `chart_chrome` section: the file is read once through `DurableContainer::inspect` (never
  quarantined, moved or rewritten, and left in place afterwards), a missing or unusable file
  leaves the section at its defaults, and a document that already has chrome keeps it. An
  envelope whose schema is newer than the build's newest supported schema is a
  newer-version document, not corruption: a load reports it without quarantining the file or
  offering an older copy, a write never replaces it, the workspace opens read-only for the
  session with a persistent notice, and the readiness gate refuses it. Restore outcomes the
  user must see (fallback restore, defaulted layout, newer-version read-only) are persistent
  `UserNotice`s with an Open folder action through
  `platform_runtime::reveal_in_file_manager`.
  `the_workspace_persists_through_the_durable_container` rejects a
  second container or a direct writer, `.bak` or `read_to_string` path in the workspace
  file's owner and any container or file writer in `chart_chrome.rs`.
- Trading SQLite persistence lives under `trading_runtime/src/store/` by table family.
  `schema.rs` retains the V1–V35 migration sequence and documents what each version adds; a
  released migration is never edited or reordered. Rules the migrations and owner rely on:
  - Migrated legacy instruments stay route-less until verified Terms arrive. The legacy
    `managed_brackets` and `protective_orders` tables drop only in the gated
    `finalize_group_migration` step (after the group backfill and the runtime conversion of
    awaiting brackets), never in the migration chain, so a failed conversion keeps its rows and
    retries on the next start. The later backfills (cash ledger, cost basis, instrument class and
    price-grid columns) run once per store through `complete_post_group_migrations`. Until then a
    gated pre-group store keeps the legacy starting-equity math, reads trade-cycle open times as
    unknown, and a check that cannot read its position blocks instead of guessing.
  - A simulated account's balance is the exact sum of its cash-ledger entries. Retention folds
    each pruned fill prefix and its ledger entries into position and ledger checkpoints inside
    the deletion transaction, and recovery rebuilds a checkpointed position as checkpoint plus
    the retained fill suffix.
  - Each simulated fill carries one equity sample inside its commit transaction. The 60-second
    owner timer adds a sample only when equity changed, plus one at each risk session boundary,
    and a 1,440-entry in-memory ring per account is rebuilt from the durable history at open.
    Retention downsamples minute samples older than seven days into last-of-hour rows and drops
    hourly rows older than a year, with both windows trailing the newest sample so a backward
    clock correction cannot mass-expire history.
  - The owner timer rolls each account's risk session at its configured boundary (UTC midnight by
    default, 17:00 America/Chicago for futures) in one transaction: it persists the rolled row
    with the realized baseline, resets the daily meter, releases only daily-meter locks (manual
    locks survive) and writes the boundary equity sample.
  - Closed-trade keyset pages are read-only. Migrated exits without recorded P&L are identified
    by a reduction of the position's prior signed quantity and keep unknown P&L. The old P&L
    tables and per-fill columns stay unread until a deferred removal migration.
- Broker accounts are netted futures accounts. Broker fills run through the same `positions`
  ledger as practice fills; the server-held target and stop levels are kept with their entry
  order (`broker_bracket_levels`). A venue position report sets only the open P&L, and a
  reconcile snapshot that disagrees with the ledger rebases the position in one transaction.
  Broker accounts write no cash-ledger entries (their balance is the venue's), and a broker venue
  declares its `VenueCapabilities` (held bracket levels, client order id length) when attached.
  A broker account admits no new risk-increasing order until the current venue session has
  reconciled it, nor while it holds an unresolved contract (a fill or position the owner could
  not account, which also lowers the reconcile replay floor); cancels, exits and flatten stay
  allowed. Broker mirror order IDs come from the owner sequence, a fill before its ack binds the
  unbound order by client id, and a reverse sends only its exit until the position is flat; a
  reverse still waiting at restart is dropped with an `InterruptedReverse` recovery notice. Venue
  refusals arrive as `VenueUpdate::OperationFailed` and become bounded owner `VenueNotice`s (32)
  shown on the desktop feedback line; every relay command has a 30-second deadline, and an
  unanswered command forces a reconcile.
- Trading workflows, Economic/Fundamentals Context (`context_runtime`), and the disabled AI
  Assistant (`assistant_runtime`) have been removed; legacy SQLite `workflows` tables and persisted
  protobuf context-panel fields remain tolerated on read for backward compatibility with stores
  written by released versions.
- Order templates (ATM strategies) are owned by `trading_runtime::order_templates` (table
  `order_templates`): at most 64, a save past the bound is refused and none is evicted. Each
  holds a name, a default quantity, one stop, one to `MAXIMUM_BRACKET_TARGETS` targets whose
  quantities split that quantity exactly, and an optional trailing stop. The owner validates
  every revision, and their `user-<hex>` identities are reserved apart from the internal bracket
  templates. `place_bracket` with a template's identity places its bracket (an unpriced entry is
  priced at the touch, a resting one keeps its price), and removing a template keeps the groups
  already placed with it. The desktop chart chrome keeps only the selected template
  (`WorkspaceChromeState.order_template`, tag 21; none places the ticket's own bracket). The order
  ticket, the buy and sell shortcuts and the chart trade bar read that choice at the click or
  key, and a selected template that is no longer saved refuses the order instead of placing it
  unprotected or with another bracket. A template's stop, target and trailing distances share
  one `DistanceUnit` (V35 `distance_unit`, `ticks` for rows written before it; the stored
  `*_ticks` column and JSON names keep their released names): whole ticks up to
  `MAXIMUM_ORDER_TEMPLATE_TICKS`, or hundredths of a percent from 0.01% to 50.00%. A percent
  becomes whole ticks only at placement, through the one `DistanceUnit::ticks` rounding (nearest
  tick, at least one) of the entry's own limit or stop price, or the owner's touch for a market
  entry (ask for a buy, bid for a sell). The order ticket's own Ticks diff, stop and target use
  the same unit choice and conversion (its market reference is the book's touch, a replay's the
  replay entry), so a percent never reaches the owner or a broker as anything but ticks.
- Prop-firm risk rules are optional per risk profile: a daily profit target and a maximum
  drawdown (amount, intraday or end-of-day mode and an optional equity at which its floor stops
  trailing), with the durable equity high-water mark in `risk_rule_states.equity_peak`. Profiles
  written before they existed open with neither rule. Session P&L at the target locks the account
  with kind `profit_target`, a daily-meter lock the session boundary releases. Equity at or below
  `min(peak - amount, floor stop)` locks it with kind `max_drawdown`, which no boundary releases;
  only an explicit unlock clears it. An intraday peak follows live equity, an end-of-day peak
  rises only to the boundary equity at each rollover, and a profile revision that keeps the rule
  keeps its peak. The owner refuses a maximum drawdown on a broker account (practice only) and
  refuses either rule on a gated pre-group store until its migration finishes. The desktop
  Accounts panel's Risk rules section (`desktop/risk_rules_view.rs`) edits one practice account's
  profile as an inline draft dropped when the section or panel closes, checks it with
  `RiskProfile::validate`, sends only the saved profile through `register_risk_profile` and shows
  the owner's live risk meter and lock, with an unlock through the owner's `unlock_account`.
- Store-open preflight scratch cleanup may remove only exact preflight directories containing
  solely the expected database copy and SQLite sidecars, and exact readiness directories
  containing solely that copy, its migration backups and its preflight scratch; preserve
  unknown contents and report cleanup failures through observability.
- Candidate readiness (`aeris_desktop --desktop-readiness`) starts the trading owner only on a
  `trading_runtime::ReadinessDatabaseCopy`: the database file and its sidecars are copied
  beside it under the instance lock without opening the original through SQLite (even a
  read-only connection creates WAL sidecars), so the user's `trading.sqlite3` keeps its bytes
  and `user_version` and a fresh install never creates it. The desktop writes, and the launcher
  accepts, the one `aeris_release_lifecycle::ReadinessReport` (schema 6, durable write);
  `provider_count` counts registered market providers, needs no sign-in or network, and must
  be positive. `tools/naming_check` checks the copy and the shared type.
- Simulated quote-only marks update unrealized P&L in owner memory without cloning all trading
  state or writing SQLite. Retention runs only from the owner timer at startup and hourly; each
  run writes position and ledger checkpoints in the same transaction before pruning fills or
  ledger entries (a crash leaves neither), never deletes rows referenced by an open order or a
  live order group, and deletes at most 5,000 rows from each table per run. Commands, quotes
  and store open never perform retention.
- Trading consumers subscribe through `TradingService::subscribe` instead of polling snapshots:
  the owner publishes a typed `TradingEvent` carrying the bounded `WorkingSet` after every
  revision-changing step, coalesces quote-only mark changes to one publication per 100 ms with
  a trailing flush, and stays silent while idle. At most eight live subscriptions exist, each
  with a 1,024-event slot that overflows into a `lagged` resync with a fresh working set; paged
  order and closed-trade history are served by the `aeris-trading-history` thread on a
  read-only SQLite connection with at most 500-row keyset pages. Trade pages are scoped
  to one account and use exit time and exit fill ID as the stable cursor; they project
  exact per-exit P&L through the same round-trip projection as the owner, using at most
  500 fills per historical cycle prefix, and carry the registered terms of the instruments
  they reference. Exact average entry and exit prices are presented at the instrument's
  price-grid precision (`PriceGrid::display_decimals`); an unknown grid shows the exact value. The working set projects registered terms only for
  open orders, open positions, its fills window, ticket interests, workflows and copy dispatches; its newest event and fill windows each
  have a 500-row limit, and round trips use at most 500 fills plus open positions. Every
  closed round trip carries its durable exit fill ID, distinct even for partial exits of
  one cycle; an open round trip has no exit fill ID. Active
  bracket/protection views come from a live group-id index held in `StoredState`, changed
  atomically with every owner group transition and seeded on recovery, never a scan of terminal
  group or order history. Broker connection, risk profile/meter, session plan
  and market observation error projections remain owner-owned.
- `TradingSnapshot`, `TradingService::snapshot`, its command and ledger construction are
  available only under `cfg(test)` or the explicit `trading_runtime/test-support` feature;
  only dev-dependencies may enable that feature (`trading_runtime_test_features_are_dev_only`
  checks every manifest, including `[features]` forwards). Desktop production and probes use
  subscription working sets and paged history, never the snapshot API.
- Desktop production trading reads use the subscription-backed `TradingStore`, never
  `service.snapshot()`, `trading_service.snapshot()` or `trading().snapshot()` on the owner.
  `desktop_trading_reads_come_from_trading_store` checks these calls under `apps/desktop/src`.
  Trading updates are applied on subscription wakes, not a render-path or 250 ms timer.
- Trade copiers are owned by `trading_runtime` (`copier.rs`, the V6 copier tables): one
  revisioned copier per practice source account with 1 to `MAXIMUM_COPIER_TARGETS` (32)
  practice targets, each with an exact quantity multiplier. The owner refuses a broker source or
  target on save and refuses a source order while an enabled target is no longer a practice
  account. Only single `place_order` placements are copied; brackets, template orders,
  modifications, cancels and flatten are not. The working set publishes every saved copier and
  the owner's newest `MAXIMUM_COPY_DISPATCHES` (128) copy results, oldest first; those results
  are process-local and never persisted. The desktop Accounts panel's Trade copier section
  (`desktop/trade_copier_view.rs`) edits one inline draft per pane, dropped when the section or
  panel closes, checks it with the owner's `TradeCopierConfig::validate` and sends only the saved
  configuration through `register_trade_copier`. There is no remove command: pausing the copier
  or a target stops copying.
- The desktop bottom panel keeps recent fill-based round trips as its live trade head.
  It requests owner-projected historical closed-trade pages per account through the
  read-only history worker on a background thread, merges accounts newest-first and
  deduplicates by exit fill ID against the live head. Historical P&L is shown as received
  from the owner, including unknown values. At most four 500-trade pages are retained,
  with a visible cap; account changes and lagged subscription resync fence old completions
  and reload the first page.
- The `trading_runtime/test-observability` feature is enabled only by the desktop's
  dev-dependency (the same `naming_check` rule) to count calls to the instance's real `TradingService::history` API
  in idle regressions. Default production builds carry no history-read counter.
- Validation runs use `platform_runtime::data_root` isolation and an exclusive per-root instance
  lock. They must not overlap the production data root, probe production vault entries, migrate
  legacy state, write installed-app identity, promote launchers, or run updates. Every data root,
  production included, has exactly one process owner, and vault namespaces are isolated per
  validation root.

Architecture assertions in `tools/naming_check` are authoritative when they are stricter than prose.
Its source scans strip only balanced `#[cfg(test)]` module bodies, so production code after a test
module is still scanned, and every allowlist entry must carry a written reason; stale entries fail
the check.

## Market-data and provider work

- Keep the four coordinator command/event characterization scenarios under
  `market_service/tests/characterization.rs` and the deterministic market replay scenarios under
  `market_service/replay/mod.rs`; lifecycle refactors change their expectations deliberately and
  never delete a scenario to make a gate pass.
- Live market probes run only from `tools/aeris_probes` on an isolated validation root with an
  exclusive instance lock. The optional `probe` feature's bounded Hyperliquid fault control
  interrupts only its WebSocket; never use a process-wide proxy that blocks catalog HTTP.
  `paper_trading_probe` exercises the practice trading lifecycle on the public Hyperliquid feed,
  and `workflow_probe` drives saved workflows through the owner on that feed (a live price cross,
  position opened and closed triggers, a time-of-day close and a trading restart that fires
  nothing again).
- Live market gate evidence (`aeris_platform_runtime::LiveMarketGateRecorder`) compiles only under
  `cfg(test)` or the `aeris_platform_runtime/live-gates` feature. Only dev-dependencies, the Rithmic
  adapter's `live-gates` feature (required by `rithmic_test_smoke`) and the desktop `diagnostics`
  feature may enable it; `live_market_gate_stays_out_of_production_builds` enforces this.
- The trading owner's quote-interest revision is durable store metadata: the market coordinator
  fences stale revisions for its whole lifetime, so a trading-owner restart must resume above the
  fence, and a provider reconnect republishes trading sessions before its `Feed::Live`. The trading
  owner bounds ticket interest at 64 routes and its combined quote interest at 256.
- Coordinator-owned watchdog, history retry and trade-handoff timestamps use the injected
  `market_service::clock::Clock`; direct system time belongs only in `SystemClock`.
- Provider reconnect scheduling uses the bounded `market_service::reconnect::Backoff` policy;
  the Rithmic adapter alone retries transport, while its non-transport session replacements
  wait at least one second. Never stack a coordinator transport retry on that adapter.
- Every Hyperliquid info request spends from the adapter's one process-wide weight budget
  (`hyperliquid_market/src/budget.rs`: 1,000 of the documented 1,200 weight per minute per address);
  never send an info request around it.
  Background requests (market scans) may spend at most 700 of each window, keeping
  `FOREGROUND_RESERVE_WEIGHT` (300) for charts, search and the catalog.
- Market scans are owned by `market_runtime`: `scan.rs` holds the provider-neutral definition,
  request, result and evaluator, which calls the same `aeris_charts_indicators` functions as
  the chart (the one other crate `naming_check` lets depend on them besides `study_sdk`).
  `ScanProviderMarkets` enters through `MarketService::scan_provider_markets` and the catalog
  channel under `CommandKind::Scan` fences (no response deadline; a newer generation supersedes
  the pass), and each consumer keeps one `catalog_scan` publication slot. Hyperliquid runs it on
  its own `aeris-hyperliquid-scan` worker (`hyperliquid_market_scan.rs`, so search keeps its
  deadline) with background-priority candle requests, a two-job queue where the newest wins, an
  in-memory bar cache bounded at 600,000 bars (3,000 per market), at most one publication per
  second plus the final one, and only `SeriesError::BudgetExhausted` retried. Scans never
  install chart demand or canonical series. Bounds: 8 conditions, period 250, 1,024 markets,
  500 results. Only the saved definitions persist, as `WorkspaceState.screener_scans` (tag 23,
  at most 64, sanitized through `desktop/saved_scans.rs`); the desktop Scans tab re-runs a pass
  30 seconds after each completed one only while it is shown.
- Generic market-service lifecycle, history, calendar, quote, outbox, coordinator, realtime,
  runtime and publication code must not contain provider identity literals. Provider-specific
  capabilities and user-facing presentation metadata are declared with provider registration;
  provider wire aggregation belongs to its adapter, not `ChartInterval`.
- Market session and cadence decisions use the provider-neutral market calendar. Exchange
  codes share one normalization table; generic calendar code contains no provider identity
  literals and does not import an adapter-owned exchange calendar. Unknown week/month
  boundaries reject demand explicitly rather than installing a silent live series.
- Dated provider calendar updates enter the coordinator behind the current provider-generation
  fence and expire into the instrument's recurring calendar or Unknown. Session, week and month
  trade-built bars and tape trading dates use that same calendar, not fixed daily seconds.
- Provider events and history completions carry registry-minted `Epoch<ProviderTag>` identities;
  the coordinator rejects retired epochs by equality and counts their drops. Adapter wire
  generation numbers never serve as market event identities.
- Every runtime-to-consumer market event variant leaves the coordinator inside a
  `Fenced<ConsumerTag, MarketRuntimeEvent>` envelope for that registered consumer lifetime;
  selection-bound events are rejected against the exact current demand before delivery.
- Trades, aggregate depth and order levels are separate additive streams. Aggregate depth comes only
  from a provider's price-level feed, never from order-level data. `MarketStream::OrderLevels` is
  explicit consumer demand (depth demand alone never subscribes it); the coordinator admits at most
  the provider's `maximum_order_level_instruments` and reports the rest as `BudgetExhausted` without
  evicting an admitted instrument. A gap or bound violation empties the bounded `MarketOrderLevelView`
  until a covering provider image arrives, and order levels are never persisted. A duplicate or
  unknown order ID or a provider refusal also empties the view. Views keep at most 32 prices per
  side and 64 orders per price and are delivered only in-process inside the fenced order-book
  snapshot. The desktop demands order levels only for a shown Queue column on the docked book;
  provider caps are 8 instruments per session for Rithmic and 0 for Hyperliquid. A refused Rithmic
  DBO snapshot never ends the session or publishes its image; it spends the bounded resnapshot
  budget and then disables order-level depth for that session.
- Rithmic clocks stay in their own fields: gateway `ssboe/usecs` only as `provider_unix_nanos`,
  exchange `source_*` only as `exchange_unix_nanos`, and `jop_*` is never published. No clock
  stands in for a missing one. Live trades meet history on
  `QualifiedTimestamp::history_clock_unix_nanos`.
- Trade-tape sweep classification lives in `market_runtime`
  (`market_service/trade_sweeps.rs`): it runs once per ingested trade (and on every retention
  eviction or session reset) over the trailing 512 retained prints with the 90th-percentile
  size threshold and 100 ms grouping, so consumers never reclassify the tape. The coordinator
  publishes fenced `TradeTapeUpdate` events carrying
  `MarketTradeTapeOperation::Reset { trades }` / `Append { from_ordinal, trades }` and the
  current sweeps; a consumer's bounded 64-entry update queue overflows into one covering
  `Reset`, and a new selection generation, provider session, prefix rewrite or eviction gap
  restarts the stream with a `Reset`. The desktop's `OrderFlowPresenter` applies the stream
  into a ring bounded at the runtime's `MAXIMUM_RECENT_LADDER_TRADES` and projects only the
  covering window or the appended suffix into the chart.
- The order-book Buy, Sell, Delta and Volume columns and the imbalance highlight read only the
  runtime's `OrderBookFrame.traded_volumes`, built from the retained ladder tape (at most
  `RECENT_LADDER_TRADE_RETENTION_NANOS`, eight minutes, and `MAXIMUM_RECENT_LADDER_TRADES`
  prints, restarted with each selection and provider session; prints without a known aggressor
  are excluded). The menu labels those columns with that window ("up to 8 min", derived from the
  constant) and the view keeps no trade state of its own. Imbalance compares buy and sell
  aggressor volume at the same price (default 3:1); a large lot is a resting quantity at or above
  the chosen whole-unit size. The volume profile's point of control is computed once per
  installed frame and only while the Volume column is shown. Column bits in
  `OrderBookColumnVisibility` are stable and never renumbered; the choices persist in
  `WorkspacePaneState.order_book` (tag 15), and a pane without it opens with the defaults and
  keeps its bytes.
- Provider catalog controls and responses pass through one bounded `ProviderCatalogChannel`
  boundary; provider-specific command translation stays with each registered channel.
- Catalog callbacks pass through coordinator-owned `CommandFences`, keyed by consumer, provider
  and command kind. Startup resolution uses its own kind, not a numeric generation sentinel;
  consumer retirement clears every pending command through `ConsumerRegistry::remove_consumer`.
  Every search and selection carries a 45-second response deadline after which the coordinator
  rejects it as timed out, and a catalog rejection names its search or selection lane explicitly;
  consumers never infer the lane from the rejection reason.
- Symbol search keeps one catalog-search slot per consumer and provider. The Rithmic catalog runs at
  most one search at a time, keeps only each consumer's latest queued search (rejecting the replaced one
  as superseded) and caches its product listing once per session generation (at most 128 products).
  A search may carry an exchange filter that the coordinator validates; a replaced queued search is
  rejected as `SupersededSearch` and a lost session as `DispatchUnavailable`.
- Chart selections, including startup and restored instruments, resolve and install demand through
  the coordinator's `select_and_demand` command; desktop code never owns startup catalog resolution
  or interprets provider display text as a readiness signal.
- `HistoryTracker` alone owns per-series current/backfill lanes, retry deadlines, empty coverage,
  detached windows and cancellation. History requests and completions carry the same exact
  provider/demand/sequence ticket; retirement prunes the tracker, never parallel coordinator maps.
  When a trade-built series' covering request exhausts its bounded retry budget, the runtime opens
  a live-only series from the trade stream with the provider-neutral `HistoryUnavailable`
  presentation and keeps one slow probe (`HISTORY_UNAVAILABLE_RETRY_DELAY`) armed instead of
  restarting the fast retry budget; a later covering snapshot merges under the trade-built bars and
  reseeds the live handoff from canonical. An exhausted backfill lane keeps its failed cooldown
  until fresh demand.
- Candle series control and the single forming bar belong to `market_service::lifecycle::SeriesLifecycles`.
  Retired candle handlers must not return, and lifecycle transitions use the injected clock rather than system time.
- Stall recovery considers every live candle and trade series while its calendar is open;
  closed sessions never recover for silence, and unknown sessions use a longer
  300-second threshold.
  A trade-built series counts a newer quote on its instrument as progress; a provider-candle
  series counts only a live candle, never a quote. Either threshold doubles after each stall
  recovery that no trade (or, for a candle series, no candle) followed, up to eight minutes.
  Practice session checks use the same calendar for every provider.
- Verify protocol fields, precision, timestamp meaning, ordering, snapshot semantics, and recovery
  against current provider documentation or representative observed responses before depending on them.
- Keep provider identity, local ingestion order, and continuity evidence separate. Never infer sequence
  semantics from an opaque identifier or hash.
- Use fixed-point values with explicit scales and provenance. Do not round provider data merely to fit
  an existing assumption.
- Required wire fields must be validated, not silently defaulted.
- Tests should use minimal sanitized fixtures faithful to real shapes. Never store credentials, account
  data, or raw private payload dumps.
- Rithmic production credentials never enter source, chat, logs, CI, or environment files. Native vault
  storage is the credential boundary. The market runtime publishes provider-owned static login fields
  through `ConnectMethod::VaultCredentials` and exposes provider-id-keyed saved summary, sign-in,
  forget and server/system discovery; the Rithmic implementation alone verifies and writes its
  native-vault entry. Saved login summaries and server/system discovery never contain the user ID
  or password, and submitted field values never derive `Debug`. Live/test provider sessions must
  respect provider concurrency limits.
- Desktop connection rows come from `published_provider_descriptors()` exactly once per registered
  provider. `desktop/provider_login.rs` renders the published vault-login field schema and
  calls only provider-id-keyed market-runtime login methods; the desktop never imports a
  provider-specific login summary/server or writes a credential outside the runtime's vault seam.
  `tools/naming_check` keeps this component in the native-vault and rendering-boundary checks;
  its former Accounts-panel, login-form and workspace-surface identity exceptions are removed.
- Broker orders reach Rithmic only through the venue relay in `market_runtime::rithmic_venue`, started
  once by `MarketService::attach_broker_venue` on its `aeris-broker-venue` worker. It reads the same
  vault login and routes demo logins (the Rithmic Test gateway and Rithmic Paper Trading) and live logins
  alike: every reported account carries the environment its login serves, and the trading owner sends
  demo and live broker accounts through the one `VenueRoute::Broker`. Each connection attaches a new
  venue session generation with Rithmic's `VenueCapabilities`, so the owner reconciles every account
  after a reconnect; the desktop only connects the trading owner's attach and inbox handles to it.

The licensed Rithmic proto kit (the R|Protocol `proto` schema folder) remains outside Git. Its
canonical local copy is `C:\rithmic_proto_kit\proto`; the repository reaches it through the ignored
`rithmic_proto_kit` junction, which the adapter's build script reads as `rithmic_proto_kit/proto`.
The backup copy is the R|Protocol API 0.89.0.0 download at
`C:\Users\devraj\Downloads\Aeris\RProtocolAPI.0.89.0.0\0.89.0.0` (its `proto` folder holds the schemas).
When the canonical copy or the junction is missing, point the junction at that backup folder.
The build script silently compiles without Rithmic when `rithmic_proto_kit/proto` is absent, so
confirm the junction resolves before any local build meant to include Rithmic.
Do not vendor or modify either copy.

## Operating constraints

1. **Local-first, no server in the market-data path.** No Aeris server receives, stores, processes
   or relays market data, orders or account state, and no feature may depend on one.
2. **Exchange data stays on the user's machine.** Broker data is processed only in the desktop
   process. Aeris must not redistribute exchange data or its derivatives.
3. **Public non-exchange data is fetched directly from its official source**, with the user's own
   free API key where required.
4. **User-owned data is stored locally.** Optional sync uses a folder the user controls.
5. **Provider access is gated.** Features that need a gated provider (Rithmic) are designed now and
   qualified after onboarding; anything buildable on public data or the simulated venue proceeds
   first.

### Data licensing checklist

A release gate, not legal advice. Before a feature that stores, derives or transmits exchange data
ships, confirm against current CME policies, the Rithmic agreement and any broker agreements:

- Local storage of recorded trades and depth for the subscriber's personal replay and review.
- Display of derived values (queue position, detections, footprint and profile statistics).
- Alerts leaving the machine carry event descriptions, not exchange prices or quantities, unless
  explicitly allowed.
- Professional versus non-professional subscriber status.

Record the reviewed policy versions in the feature's release notes.

## Aeris Charts

Aeris Charts is a separate pinned Git dependency. Do not clone or vendor it into this repository.
Host integration belongs in `crates/ui/chart_integration`. When intentionally updating Aeris Charts, change
only the `aeris_charts_*` revisions required by that update; do not update GPUI incidentally.
`aeris_charts_revisions_are_identical_and_locked` in `tools/naming_check` requires every
`aeris_charts_*` workspace dependency to carry one git source and revision and `Cargo.lock` to
resolve every `aeris_charts_*` package to it, so a bump changes the revisions and the lockfile together.

Chart behavior is owned by Aeris Charts, never re-implemented here:

- `crates/ui/chart_integration` is product glue only: the market-data bridge, trading, alert, study, and
  order-flow projections from the runtimes, design tokens, legend and menu UI, and workspace persistence.
- Pointer, wheel, and keyboard input reach the chart through `aeris_charts_render_gpui::input` and the
  engine's `input_*` controller, one adapter call per GPUI listener. Never add gesture routing, hover or
  cursor arbitration, key bindings, drawing-tool mirrors, host-side drawing state (locks, selection,
  creation), brush styling, or other engine-owned state to Terminal. `tools/naming_check` rejects the
  engine's low-level interaction primitives in this crate.
- Chart requests to the host (pane activation, context menu, settings, study removal, undo and
  redo of edits the host recorded in the chart's one engine-owned history) leave
  `AerisChartView` as `ChartHostEvent`s (`view/host_events.rs`) that the desktop subscribes to per
  chart. `chart_host_requests_are_emitted_events_not_pending_polls` rejects chart-side `pending_*`
  request fields and `take_*_request` drains in chart integration and desktop production source.
- Hollow candle bodies are the engine's `CandleBody` series style: Terminal selects it through
  `set_candle_body` and supplies only theme colors through the appearance APIs; a hollow direction
  leaves its body unfilled while the frame and wick carry the direction color.
  `chart_integration_candle_bodies_are_engine_owned` rejects the retired host transform names
  `hollow_appearance` and `hollow_base` in chart integration and desktop production source.
- Heikin Ashi is the engine's per-series `heikin_ashi` projection of the product bars, selected
  with the chart type; raw OHLC stays the bar data. Renko, Kagi, Point & Figure and Line Break
  are not offered: Aeris Charts' synthetic transforms produce a sequence domain the time-based
  product series cannot carry, and Terminal must not rebuild bars to compensate.
- The TPO is a chart type (`ChartType::Tpo`), not an indicator: it turns the product price
  series into Aeris Charts' TPO series (`SeriesKind::Tpo`), which draws one profile per trading
  session in place of candles. The session volume profile is Aeris Charts' periodic profile
  presentation over the product bars and draws for chart types with OHLC bars, the TPO
  included. Both live in `view/session_profiles.rs`. The host supplies only the trading days
  through `TradingSessionCalendar`, which the desktop implements over the market runtime's
  recurring calendar (`MarketService::trading_sessions`; a continuous market's day starts at
  00:00 UTC, an unknown calendar draws nothing), a row size on the price grid and theme colors.
  The TPO settings persist in `WorkspaceChartState.tpo` (tag 23) and are edited in the chart
  settings panel; the session volume profile's persist in
  `WorkspaceChartIndicatorState.session_profile` (tag 4). A document without either keeps its
  bytes and a damaged value restores the defaults. Workspace schema 7 moves each pre-7 `tpo`
  indicator entry's settings to `WorkspaceChartState.tpo` and, when it was shown on a candle,
  Heikin Ashi or bar chart, makes that chart a TPO chart; indicator templates drop the entry.
  Neither enters the undo history. Profile drawings read their source from Aeris Charts: the product
  bars register their volume with `set_series_volume_source`.
- Order-flow sweep classification and tape continuity are runtime-owned: chart integration's
  `apply_order_flow_trades` takes the runtime's `Reset`/`Append` decision as a
  `OrderFlowTapeChange` and never reclassifies the tape or diffs ordinals.
  `chart_integration_has_no_order_flow_analytics` rejects the retired host names
  `classify_order_flow_sweeps`, `order_flow_resume_ordinal` and `invalidate_order_flow_prefix`
  in chart integration and desktop production source.
- When a chart feature needs more from Terminal than data, product policy, or a platform-only effect, the
  missing operation belongs in Aeris Charts. Add it there first (a coordinated two-repository task), push
  it, then bump the pinned revision here; never compensate with Terminal-side wiring.
- After bumping Aeris Charts, check for engine capabilities Terminal is not yet using (for example a new
  controller behavior or host request) instead of assuming the pin bump alone delivered them.

## GPUI

GPUI comes only from upstream Zed, `https://github.com/zed-industries/gpui`, at one exact
revision (currently `29358526`), never from crates.io or a fork. `Cargo.toml` names that revision
on `gpui`, `gpui_platform` and `gpui_sum_tree` (aliased as `sum-tree`), and Aeris Charts pins the same
revision in `aeris_charts_render_gpui`. Because both repositories name the identical Git source and
revision, Cargo resolves exactly one GPUI without any `[patch]` table; a mismatch splits GPUI types
across two sources and fails to compile.

- `standalone_gpui_has_one_locked_source` checks the lockfile against the workspace revision,
  including the macros and sum tree. Keep the desktop manifest and macOS text features enabled.
  The vendored GPUI Base is a desktop subset. Reconcile its retained modules against the revision
  in its package metadata, keeping Aeris input and native bridge customizations.
- Updating GPUI is its own task, never a side effect of another change. Move Aeris Charts first:
  change its GPUI revisions, run `cargo update -p gpui -p gpui_platform`, adapt to upstream API
  changes, pass its gates (including the GPUI tests and pixel-parity harness) and push it. Then
  change all three revisions here together with the `aeris_charts_*` revisions, run
  `cargo update -p gpui -p gpui_platform` so the lockfile moves with them, run the full gates and a
  release build that renders correctly on Windows, and build macOS through the preview lane before a
  release.
- Rendering fixes Aeris needs from GPUI are proposed upstream as changes Zed itself could merge;
  product behavior stays in this repository. Do not reintroduce a fork or a `[patch]` redirect to
  carry them.

## Authentication and website coordination

Desktop sign-in is mandatory and uses the Aeris Cognito user pool (`us-east-1_05pNG4EOF`, public
native client `tlnlg2amke4k2v9v2k84vvg87`, hosted sign-in at `https://auth.aeristerminal.com`). These
values are compile-time constants in `account_runtime` (`AccountServiceConfig::production()`); no
environment variable selects an issuer. The runtime discovers endpoints from the exact issuer, uses
PKCE with `scope=openid email profile` and a loopback redirect `http://localhost:<port>/callback` on
the fixed ports 47210, 47211 or 47212 (bound on both `127.0.0.1` and `[::1]`), and verifies the
RS256 ID token with `ring` against the issuer JWKS (issuer, audience, `token_use=id`, expiry, nonce).
Only the refresh token and the cached profile (`sub`, email, name, picture) are stored, in the native
vault; there is no lease, device key or entitlement, and every signed-in account shows the
"Unlimited" plan. The account runtime downloads the profile picture itself on a background thread
(`https` only, at most 1 MiB, a 15-second timeout, PNG/JPEG/GIF/WebP by signature, one retry per
address after five minutes) and publishes the bytes in `AccountView`; the desktop renders them as a
GPUI image and installs no GPUI HTTP client. An unreachable provider keeps a saved session signed in (Offline) with bounded backoff;
only a rejected refresh grant signs out. Sign-out revokes the refresh token, deletes the vault entries
and returns to the sign-in gate. `apps/desktop/src/account/mod.rs::sign_in_required` is the one policy:
every process except a validation data root installs the account session. Before the first usable
session (signed in or the cached Offline one) only the local trading store, the account session and
persistence paths exist: the desktop entrypoint shows the sign-in window, and
`start_signed_in_runtime` (market runtime and provider sessions, context sources, the
market-demanding workspace, the trading market feed and the broker venue relay) runs only when the
`services::SignedInStart` gate releases it, exactly once per process; a validation root runs it
directly. After a later sign-out the workspace window renders `desktop/sign_in_gate.rs` (no
workspace handlers or trading hotkeys attach behind it), but provider sessions and the venue stay up
until exit because `MarketService::shutdown` is final and cannot restart in-process; the next sign-in
starts nothing new. `tools/naming_check` keeps these owners out of the entrypoint. Tests must not call `start_restore` or touch
the native vault; use injected vaults and `AccountService` test seams. Manage Profile opens
`https://aeristerminal.com/account/`.

The desktop `DesktopAccount` session paces its own status fetches on its poller thread and runs
weakly held change wakes (at most 8) after each presentation change; the sign-in window and
workspace windows re-render on those wakes and never poll it. Plan limits come only from
`account::plan_policy()` (unrestricted for every account); workspace code never defines product
limits, and its 8-tab and 64-pane bounds are resource bounds. `tools/naming_check` rejects window
account polling and the removed plan placeholders.

The sibling website is at `C:\Users\devraj\Downloads\Softwares\aeris-website`. Inspect both repositories for future auth/profile/subscription changes, and preserve unrelated edits there. Keep tokens and credentials out of UI and logs.

## Design system coordination

`crates/ui/design_system/platform.css` and the Rust tokens in `crates/ui/design_system/src/lib.rs` are
the native platform design-system source. Platform design-system changes are made in this
repository only; the website keeps its own stylesheet and needs no update. When changing platform
tokens such as colors, typography, radii, or interaction states, update the native source and Rust
token mapping together.

There are two themes, light (`:root`) and dark (`.dark`); the desktop opens dark through
`AerisTheme::initial()`, and `AerisTheme::for_mode` resolves either. There are no theme presets, no
`data-theme` blocks and no legacy token names: tokens are the `--group-role[-state]` names in
`platform-CSS.md` (`surface-primary`, `border-primary`, `text-tertiary`, `accent`, `danger`, `positive`,
`negative`, and so on), and the build fails on anything else. Floating layers, dropdown and context
menus included, take their colors from the one `popover_colors` through `popover_surface`: in
light they sit on `surface-primary` with a `border-primary` edge and `hover-bg`/`active-bg` rows
(light `surface-secondary` is kept for secondary buttons and inputs), and in dark on
`surface-secondary` with a `border-secondary` edge. Buttons inside a floating layer use
`on_popover_surface`. `crates/ui/chart_integration` projects the active mode onto Aeris Charts
through its existing appearance and options APIs (`PlatformPalette`); candles rise in
`positive` and fall in `negative`. `--surface-backdrop` is the workspace page backdrop and paints only
the page background behind the workspace panel gaps and the rounded panel corner rings
(`terminal_view.rs`, `theme.rs`), never a component fill, and chart integration never projects it onto Aeris Charts. Radii are the scale `xs` 1px, `sm` 2px,
`df` 3px, `lg` 4px, `xl` 6px, `2xl` 10px and `full` (`RadiusToken`); the default radius `df` is used almost everywhere (buttons, inputs, chips, segmented controls, dropdown and context menus, menu rows) and `full` only for pills, toggle tracks and track tabs (the track and each tab).
Buttons have six variants (default, secondary, inverse, accent, danger, ghost); Buy is accent and Sell
is danger on every order type. Order book and footprint bars draw `AerisTheme::book_bid` (the
`positive` token) and `AerisTheme::book_ask` (the `negative` token in dark, the single literal `#ffacbf`
in light) at 0.8 fill opacity inside a full-opacity 1px border, with `text-primary` numbers. The
workspace schema keeps tag 23 of the former `theme_preset` field retired: it is ignored on read and
never reused.
The color choices (`--swatch-*` picker swatches, `--swatch-default` and `--session-plan-level`) are
Aeris-owned, not Theme System palette entries. A user's choice is stored as its value, so they are
declared once in their own `:root` block and the build rejects them in `.dark`.
`colors_come_from_tokens` in `tools/naming_check` rejects quoted CSS hex values and all-numeric
`rgb`/`rgba`/`hsl`/`hsla`/`from_rgb8`/`from_rgba8` constructors in production `apps/desktop`,
`chart_integration` and `terminal_ui` source; files compiled only through a `#[cfg(test)]` module
declaration are outside the scan. Its only counted exceptions are the color picker's spectrum stops
and the retired Aeris Charts colors the workspace migration chain recognizes: the legacy series
fallbacks (schema 3) and the former market up/down pair with its tints (schema 5), which then
follow the theme.

`platform-CSS.md` holds the exact platform CSS (identical to the design system's `platform-CSS.md`) and the rules for using it. Read it before
any UI work and always follow it: every color, radius and border width comes from a token, never a
hardcoded value or an ad-hoc alpha tint. Keep `platform-CSS.md`, `platform.css` and the design system identical;
the Aeris-owned color choices live only in `platform-CSS.md` and `platform.css`. The spec leaves typography to the app, so `platform.css` alone adds the bundled Inter and Manrope faces (see the Localization section).

## Verification

Use focused checks first:

```text
cargo check -p <crate> --locked
cargo test -p <crate> --locked
cargo clippy -p <crate> --all-targets --all-features --locked -- -D warnings
```

Before a completed native delivery, run the relevant broad gates; for release-quality changes use:

```text
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
```

Do not suppress a new failure just to make a gate green. Fix failures caused by the change and report
independent baseline failures precisely.

CI runs the same gates on GitHub-hosted runners. `.github/workflows/ci.yml` triggers on `push` and
`pull_request` to `main` and on `workflow_dispatch`: `windows-latest` runs fmt, clippy, the workspace
tests and `aeris_naming_check`, and `ubuntu-latest` runs fmt and naming_check.
Windows workspace tests use the default parallel `cargo test --workspace --all-features --locked`.
GPUI tests that open a desktop service fixture hold `WindowCleanup` for the test scope.
The pinned test macro calls `App::quit`, which leaves test windows alive. The guard calls
`TestAppContext::quit` to release the visual contexts and their service handles.
Desktop bridge wake listeners must unregister their GPUI task waker when a notification
completes or the listener is dropped, so a late publication cannot wake a retired test
scheduler. GPUI interaction fixtures use an injected empty trading store, not a live
subscription thread that can wake GPUI's deterministic test scheduler from outside it;
the real subscription bridge has separate owner-level tests. The workflow keeps
`permissions: contents: read`, concurrency cancellation and `AERIS_RITHMIC_KIT_DISABLED=1` (hosted
runners have no Rithmic kit; kit-gated code is skipped there). `pull_request_target`, `secrets.`
references and self-hosted runners are forbidden on the pull-request path, and any workflow that uses
a self-hosted runner must stay `workflow_dispatch`-only in every trigger form; live, credentialed and
performance lanes stay `workflow_dispatch`-only. The manual `macos_preview.yml` and
`windows_preview.yml` tester builds are the only hosted lanes that may receive the Rithmic kit: only
when a lane's `rithmic_kit` input is set does it unpack the kit's `proto` folder from the
`AERIS_RITHMIC_KIT_TAR_XZ_B64` repository secret (its only secret), and it deletes the kit right
after the build and fails if the kit was not compiled in. The Windows lane packages the release binary
with Inno Setup from `apps/desktop/packaging/windows/aeris_terminal.iss` (a per-user installer that
installs the desktop directly, shares the lifecycle installer's AppId and folder, and never deletes
user data on uninstall) and smoke-tests a silent install, launch and uninstall (a launch whose
window could not open fails it); the macOS lane
smoke-launches the app bundle and ships a disk image with an Applications link. Both keep their
output only as a 14-day workflow artifact. The `Live market gates` workflow stays
`disabled_manually` in the repository's Actions settings; agents never change those settings.
`tools/naming_check` enforces this shape across every workflow.

## Build output hygiene

Cargo never removes superseded artifacts. Every distinct command, profile and feature set adds a full
new copy under `target/`, and GPUI debug builds have grown it past 70 GB in a few hours. Keep it bounded:

- Before building a desktop binary (`cargo build` or `cargo run`, debug or release) and before each
  verification batch, check the size of `target/`; run `cargo clean` first only when it is above
  30 GB. Below that, keep the cache so builds stay incremental.
- Never run `cargo clean` while another Cargo process is building in this workspace.
- Delete each validation root under `%LOCALAPPDATA%\Temp\aeris_validation\` once its run is finished
  and its evidence is recorded; do not leave per-attempt roots behind.
- The maintainer's machine also runs an hourly `Aeris Target Cleanup` scheduled task that enforces the
  25 GB cap and removes validation roots untouched for two days. It is a backstop, not a substitute.

## Release workflow

Do not publish, install, or point clients at the former Axiusflow endpoint, and the retired
publication workflow must not be restored. The launcher and desktop update-restart handshake uses
the `AERIS_UPDATE_RESTART_READY_V1` and `AERIS_UPDATE_RESTART_COMMIT_V1` lines from
`aeris_release_lifecycle`. Block plans sign `AERIS_RELEASE_BLOCK_PLAN_V2\0` followed by the
SHA-256 of the plan's JSON. Release manifests ship their exact bytes and sign
`AERIS_RELEASE_MANIFEST_V2\0` followed by the SHA-256 of those bytes, so every signed message
fits a KMS raw-message signature; they are verified before any field is read; a manifest's `minimum_launcher_protocol` is checked against
`LAUNCHER_PROTOCOL_VERSION`, never the product version. A failed block-plan delivery returns a
typed `BlockDeliveryError` and is logged before the launcher falls back to full downloads;
`tools/naming_check` rejects any `AXIUSFLOW` token in Rust sources under `apps/` and `crates/`. Releases reach users through the website download page:
after the fix is pushed to `main`, run both preview lanes with `-f rithmic_kit=true`, check that
each smoke test passed, download `Aeris-Terminal-<version>.dmg` from the
`aeris-terminal-rithmic-macos-arm64-preview` artifact and `Aeris-Terminal-Setup-<version>.exe` from
the `aeris-terminal-rithmic-windows-x64-preview` artifact, and publish them from the sibling website
with `bun run publish:desktop -- <dmg> <setup exe>` (it uploads them under `/downloads/` and
rewrites `/downloads/latest.json`, which `https://aeristerminal.com/download/` reads). Public file
names carry only the product and the workspace version (`[workspace.package] version`, semantic
versioning from 1.0.0); never put a provider name or "preview" in them. CI never holds AWS
credentials; publication runs on the maintainer's machine. Builds are ad-hoc signed on macOS and
unsigned on Windows, so Gatekeeper and SmartScreen warn on first launch. Windows builds link the C
runtime statically through `.cargo/config.toml`, so the shipped executables start on a clean Windows
without the Visual C++ Redistributable; no installer carries `VCRUNTIME140.dll`.

When the maintainer says "release the new version", run this whole path without asking again:
confirm `main` is clean and pushed; bump `[workspace.package] version` (minor when the release adds a
user-visible capability, patch when it only fixes) and run `cargo update --workspace --offline` so the
lockfile changes only workspace versions (published installer names are versioned and served with
immutable caching, so a version is never republished); commit `feat(release): release <version>` with
a release-record row naming the version and what it ships since the previous release; push;
wait for CI on that commit; run both preview lanes; check their smoke tests and the Windows checksum;
publish with `publish:desktop`; and confirm that `https://aeristerminal.com/downloads/latest.json` names
the version and the public files hash to the built artifacts. The table in the root
`RELEASES.md` is the release record.

The desktop starts its update client (`desktop/update.rs`) only in a release build, one that
carries `release_config()`; development builds and the current preview-lane installers have
none and run the desktop directly. Such a build runs the download offer
(`desktop/download_offer.rs`) instead: one worker reads `https://aeristerminal.com/downloads/latest.json`
through `aeris_release_lifecycle::newer_published_download` (HTTPS only, at most 16 KiB, at start
and every 6 hours, 30 minutes after a failure) and, when this platform's published version is
newer, shows one notice per version, a profile-menu row and an avatar dot that open the download
page; it never downloads or installs anything. A launcher update that is ready to restart shows
the same notice (once per version), row and dot with "Restart to update". Neither runs on a
validation root. Do not claim installed-app or update behavior was verified unless exercised on
that path.

Windows release builds with updates come only from `tools/release/publish_update.ps1`, run on the
maintainer's machine (never in CI). It refuses a dirty worktree, a missing Rithmic kit or release
variables already set in the shell (production also needs `HEAD` at the pushed `origin/main`),
takes the next install generation from the channel's current pointer, builds the packager without
a release configuration, then the desktop and launcher with one (verifying key read from the KMS
key), checks the launcher's `--launcher-identity`, packages and signs through `--kms-key` against
the current release (block plan) and builds `Aeris-Setup.exe` with ISCC. Only `-Publish` uploads:
the immutable release folder first, the channel pointer last, then a CloudFront invalidation and
an HTTPS read-back. `-Channel staging` (the default) publishes below
`https://releases.aeristerminal.com/staging`; production is the base URL itself.

If something fails, the user sends back `~/Library/Application Support/Aeris/logs/aeris.log` on macOS or `%LOCALAPPDATA%\Aeris\logs\aeris.log` on Windows.

## Rust and documentation conventions

- Rust edition/toolchain is repository-pinned; dependencies stay pinned to intentional versions.
- Avoid `unwrap`/`expect` outside tests and unavoidable startup invariants.
- Propagate errors intentionally; do not silently discard failures.
- Desktop library and binary deny `clippy::let_underscore_must_use` and
  `clippy::let_underscore_future`. Desktop production code must not use `let _ =`;
  propagate failures, log them through observability, or explicitly handle a typed
  retired/absent outcome. Test-only discards do not count toward the production scan.
- `tools/naming_check/ratchets.toml` holds each package's count of production `Result<_, String>`
  types and `let _ =` discards (`production_string_errors_and_discards_stay_within_their_ratchets`).
  A count above its ratchet fails; a change that lowers a count lowers the ratchet in the same
  commit; an unlisted package is held at zero, so new crates start with typed errors.
- Keep file/directory names snake_case.
- Every file under `tools/` outside its Cargo packages is named by a workflow, `README.md` or this
  file; `every_tool_script_is_referenced_by_ci_or_the_docs` in `tools/naming_check` enforces it.
  Delete a script that loses its last reference instead of keeping it.
- Desktop modules live where their `mod` declaration resolves: the library's modules directly
  under `apps/desktop/src/`, the binary's `desktop` children under `apps/desktop/src/desktop/`.
  `desktop_modules_follow_the_directory_tree` rejects a `#[path]` attribute anywhere in
  `apps/desktop/src`.
- Fix Clippy findings rather than adding broad lint suppression.
- **Extreme simplicity & AI lint ceilings (`clippy.toml` + `[workspace.lints.clippy]`):**
  - Keep functions flat and small: cognitive complexity `<= 15`, `<= 65` lines, `<= 6` arguments,
    nesting depth `<= 3` (use `let ... else`, `?`, and small pure helpers).
  - **Make illegal states unrepresentable with discriminated unions:** never pack mutually
    exclusive state into structs with `> 2` `bool`s or multiple coupled `Option<T>` fields; model
    explicit `enum` state machines with data payloads and match exhaustively (no wildcard `_ =>`
    catch-alls on internal domain enums).
  - **Zero mirror DTO layers:** share canonical domain types across in-process crates and convert
    only at external I/O boundaries (disk protobuf persistence, SQLite, exchange wire frames).
  - `todo!()`, `unimplemented!()`, and `dbg!()` are denied workspace-wide; any unavoidable lint
    exception must use `#[expect(..., reason = "...")]` rather than unreasoned `#[allow(...)]`.
- Do not create planning documents, architecture diaries, nested agent files, or duplicate README files.
  Durable architecture rules belong in code/tests/`tools/naming_check`; implementation notes belong near
  the code they describe. `repository_markdown_inventory_is_exact` walks the whole tree (vendored and
  asset folders included) and allows only the reasoned `MARKDOWN_FILES` in `tools/naming_check`;
  a stale entry fails too. There is no planning directory: state open work in the commit message
  or the delivery report, and keep the rule it protects in code, tests or `tools/naming_check`.
- The Aeris Script reference is `crates/study_sdk/aeris_script.md`; change it in the same commit as
  any change to the script directives, prelude, sandbox limits, toolchain policy or Scripts API.
- Every commit that introduces or changes an architecture restriction (a `tools/naming_check` rule, a
  crate boundary, a writer or CI rule) must also update this `AGENTS.md` in the same commit, so the
  rule lives where future agents read it.

## Business outreach CRM

Outreach to prop firms, brokers and providers is tracked in a self-hosted Twenty CRM on the
maintainer's machine. Twenty is the source of truth for outreach status, not this repository.

- Twenty runs in Docker from `C:\Users\devraj\twenty-crm` (compose project `twenty`, image tag pinned
  in `.env`) at `http://localhost:4747`, bound to loopback only (`127.0.0.1` and `[::1]`; Windows
  resolves `localhost` to `::1` first, so dropping the IPv6 binding adds ~2s to every connection).
  Containers restart automatically. The REST API allows 100 requests per 60s per key; batch and retry.
- Use the REST API at `http://localhost:4747/rest/` with the bearer key stored in
  `C:\Users\devraj\twenty-crm\api_key.txt`. Never print, log or commit that key, the `.env` file, or
  any contact data. Contact names, emails and deal notes never enter this public repository.
- Data model: a Company per firm, a Person per contact linked to the company, and one Opportunity per
  outreach relationship, named after the firm (chart-engine deals end in ` - Chart engine`).
  Company `companyType` says what the firm is (prop firm, futures FCM or IB, stock, FX/CFD or
  multi-asset broker, crypto exchange, data feed / infrastructure, trading platform, broker tech
  vendor, exchange, professional trading firm, fintech/media). Opportunity custom fields:
  `aerisRole` (supported in Aeris, pitch the Aeris platform, broker connection, data/infra supplier,
  competing platform, chart engine licensing, not a target), `fit` (strong, good, check connection
  first, good fit via NinjaTrader request, later, not a fit) with a one-line `fitReason`, plus `outreachStatus`, `priority`, `platforms`, `sentAs`,
  `firstContactAt`, `lastActivityAt`, `whatHappened` and `nextAction`; the standard `amount` holds
  any quoted annual price.
- After sending outreach or reading a reply, update the matching Opportunity in the same task: set
  `outreachStatus` and `lastActivityAt`, append a dated line to `whatHappened`, set `nextAction`, and
  revise `fit` and `fitReason` when the reply changes them. Create the Company (with `companyType`),
  Person and Opportunity (with `aerisRole`, `fit` and `fitReason`) first for a firm that is not in
  the CRM yet.
- Supported in Aeris is only for connections that are approved and working (Rithmic). A firm that
  has closed gets `outreachStatus` out of business and `fit` not a fit, with the closure date and
  source in `fitReason`. A firm we dropped ourselves gets `outreachStatus` rejected by us,
  `aerisRole` not a target, `fit` not a fit, the decision date in `fitReason` and no `nextAction`. Saved Opportunity views split the list into Supported
  in Aeris, Active pipeline, Later (needs new work) and Dead ends; keep a deal's role and fit accurate
  so it lands in the right view.
- Tradovate/NinjaTrader-only firms are not out of reach: Tradovate gives no API access for prop or
  evaluation accounts, so approval comes from NinjaTrader, and prop-firm requests are the lever. Pitch
  them and ask them to request Aeris support from NinjaTrader/Tradovate.
- Email only addresses confirmed from the firm's own site or an existing thread, and never claim live
  order routing or performance that has not been verified.

## Delivery

Report exactly what changed, what was verified, what was deployed/published/installed if applicable,
and what still requires maintainer-only credentials or visual/manual confirmation. Do not present an
untested assumption as a completed result.
