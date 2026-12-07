# Aeris Script

Aeris Script is how users write their own indicators in Aeris Terminal. A script is a Rust source
file. The Study Editor compiles it on the user's machine to a WebAssembly module and the desktop
runs that module in a sandbox with no access to the operating system. The result draws on the chart
like any built-in indicator.

This document describes what a script can do, how it is built and run, and the rules the system
keeps. The native study API that Aeris's own indicators use is in [`readme.md`](readme.md).

## The two kinds of study

| | Native study | Aeris Script |
| --- | --- | --- |
| Written by | Aeris, or a reviewed partner | Any user |
| Form | Rust crate linked into the desktop build | Rust source compiled locally to `wasm32-unknown-unknown` |
| Trust | Part of the signed application | Untrusted; runs in the sandbox |
| Registry | `TrustedStudyPackage` allowlist in `apps/desktop/src/desktop/study_packages.rs` | `SandboxedStudyRegistry` (`src/sandbox.rs`) |
| Examples | SMA, EMA, EMA Ribbon, WMA, Bollinger, ATR, session VWAP, RSI, MACD, Stochastic | Anything in the Study Editor or the Community catalog |

Both run on the same Study Runtime, so they share dependencies, settings, outputs, state rules,
alerts, scene drawing and persistence. A script is not a second engine. The runtime lives in
`crates/market_runtime/src/study.rs` and `market_service/coordinator/studies.rs`. The SDK facade
is `crates/study_sdk`.

## Writing a script

### Shape of a script

```rust
//@version=2
// @input: len | int | 20 | Length | min=2 | max=200 | group=Calculation
// @output: value | My HL2 | line | linewidth=2
indicator!("My HL2", shorttitle = "HL2", overlay = true, calc_mode = "every_tick");

pub fn run(ctx: &mut super::Ctx<'_>) {
    let len = (ctx.int("len", 20) as usize).clamp(2, 200);
    let hl2 = ctx.hl2();
    let smooth = super::ta::ema(&hl2, len);
    for i in 0..ctx.len() {
        ctx.plot(0, i, smooth[i]);
    }
}
```

- `//@version=2` selects the script format (`CURRENT_AERIS_SCRIPT_VERSION`).
- Comment lines starting with `// @` are directives. Only the first 96 lines are read for them.
- `indicator!`, `strategy!` or `library!` declares the kind, title, short title, pane and update
  cadence. The macro is read by the Aeris compiler and does nothing at run time.
- The entry point is `run(ctx)`. Two lower-level forms exist: `calculate(open, high, low, close,
  volume, out)` for one output and `calculate_multi(..., outs)` for several.
- Values are `f64`. A missing value is `NaN` and draws as a gap. The runtime never interpolates it.

### Directives

| Directive | Meaning |
| --- | --- |
| `@input: id \| kind \| default \| label [\| key=value ...]` | A setting. Kinds: `int`, `float`, `bool`, `color`, `choice`, `source`, `string`, `timeframe`, `session`. Keys include `min`, `max`, `step`, `group`. At most 32. Read in code with `ctx.int`, `ctx.float` and the matching accessors. |
| `@output: id \| title \| plot kind \| #color or key=value` | One plotted series. At most 32. Plot kinds: `line`, `histogram`, `area`, `columns`, `stepline`, `circles`, `cross`. |
| `@pane: price \| separate` | Draw on the price pane, or in its own pane. |
| `@plot:`, `@width:`, `@format:` | Default plot kind, line width (1 to 4), value format (`usd`, `volume`, `percent`). |
| `@calc: bar_close \| 250ms \| 1s` | Update cadence. The default recalculates on every tick. |
| `@level: price \| title \| solid\|dashed\|dotted \| #RRGGBBAA` | A horizontal reference line. |
| `@fill:` | A shaded band between two series. At most 16. |
| `@request_tf: alias \| timeframe [\| confirmed\|forming] [\| carry\|gaps]` | Another timeframe of the same symbol, read with `sec_close(slot, i)` and related accessors. |
| `@request_symbol: alias \| symbol [\| timeframe]` | Another symbol. |
| `@require: ...` | Extra data the script needs: `order_flow` (or `trades`), `footprint`, `quotes` (or `depth`, `book`), `open_interest`, `liquidations`. |
| `@use: project_id` | Import another `library!` project. |

An unknown directive value produces a warning with the line and a code such as
`AERIS_DIRECTIVE_VALUE`. The runtime starts market demand only for the data the directives
declare.

### What a script can read

The prelude is generated into every script. Its modules:

| Module | Data |
| --- | --- |
| `Ctx` | Bars (`open`, `high`, `low`, `close`, `volume`, time), settings, plotting, state, and the update reason. |
| `ta` | `sma`, `ema`, `rma`, `wma`, `vwma`, `hma`, `dema`, `tema`, `zlema`, `kama`, `alma`, `swma`, `mcginley`, `vwap`, `session_vwap`, `vwap_bands`, `tr`, `atr`, `variance`, `stdev`, `bb`, `kc`, `dc`, `rsi`, `macd`, `stoch`, `stochrsi`, `dmi`, `roc`, `mom`, `cci`, `tsi`, `cmo`, `wpr`, `mfi`, `cmf`, `obv`, `sar`, `supertrend`, `highest`, `lowest`, `highestbars`, `lowestbars`, `pivothigh`, `pivotlow`, `crossover`, `crossunder`, `cross`, `rising`, `falling`, `cum`, `change`, `linreg`, `median`, `percentile`, `percentrank`, `correlation`, `barssince`, `valuewhen`, `fixnan`, `nz`, `na`, `shift`. |
| `of` | Per-bar order flow: buy and sell volume, delta, trade count, POC, VAH and VAL, min and max delta, imbalance counts, `cvd(len)`, and footprint levels per price. Needs `@require: order_flow` (footprint levels need `footprint`). |
| `tape` | Recent individual trades with time, price, size and aggressor side, and a price-aggregated profile of that window. |
| `quote`, `book` | Best bid and ask, spread, mid, imbalance, and depth levels with total depth, microprice and wall detection. Needs `quotes`. |
| `oi`, `liq` | Open interest OHLC per bar, and long and short liquidations per bar per venue. Need `open_interest` and `liquidations`. |
| `syminfo`, `barstate`, `time_ctx`, `chart` | Instrument metadata (tick size, point value, currency, session time zone), historical, realtime and confirmed bar state, calendar fields and sessions, chart state. |
| `viewport`, `theme`, `text` | Visible range and pixel geometry, theme colors, text measurement. |
| `strategy` | Helpers for scripts declared with `strategy!`. |

Drawing types are `Line`, `BoxZone`, `Polyline`, `Circle`, `Label`, `Table` and `Color`. A script
creates, updates and deletes these by its own object identity. The runtime sends the chart only
the changes, never the whole scene.

### Starter templates

The Study Editor creates a project from one of six templates in `src/project.rs`:
`StatelessOverlay`, `StatefulRecursive`, `MultiTimeframe`, `DrawingTableDashboard`, `AlertStudy`
and `LargeTrades`. They compile cleanly and are the best reference for the call syntax.

## How a script is built

`apps/desktop/src/desktop/study_editor_store.rs` and `src/toolchain.rs` own the build.

1. **Static check.** The source is scanned before any compiler runs. These are refused with a
   `line:col [CODE]` diagnostic: `unsafe`, `std::fs`, `std::net`, `std::process`, `std::env`,
   `SystemTime`, `include_bytes!` and `include_str!`.
2. **Wrap.** Aeris puts the user's code into a harness as `#[forbid(unsafe_code)] mod user_study`
   and adds the prelude and the exported entry points.
3. **Compile.** A bounded background worker runs
   `rustc --edition 2024 --crate-type cdylib --target wasm32-unknown-unknown -O --error-format=json`.
   It does not run Cargo, build scripts or network fetches. The only crate a script may use is
   `aeris_study_sdk`. Compiler errors come back as structured diagnostics that jump to the exact
   line.
4. **Admit.** The module is checked before use: its ABI version, declared capabilities, size, and
   that it imports nothing from the host or WASI.
5. **Keep.** The source, the last working source (`last_good.rs`), the last working module
   (`last_good.wasm`) and its SHA-256 are stored in the project folder. A failed build never
   replaces the last working module, so a chart keeps running after a bad edit.

The authoring tools are an optional local pack: `rustc` and the `wasm32-unknown-unknown` target.
The Study Editor probes for them, offers one-click `rustup target add`, and cleans stale
`.artifact_cache/` entries. Users who never write a script install and update nothing extra. The
cache key covers the source, SDK epoch, ABI version, compiler identity and target, so an upgrade
never reuses an incompatible artifact.

## How a script runs

The sandbox is `wasmi` (pure Rust, deterministic) in `src/wasm_runtime.rs`.

- **No ambient authority.** A module that imports any host or WASI function is rejected when
  loaded (`ImportDenied`). A script cannot reach files, the network, the clock or other processes.
- **Bounded per run.** Defaults from `src/sandbox.rs`: 20,000,000,000 units of fuel, a 2,000 ms
  deadline, 64 MiB of memory and a 512 KiB stack. A runaway loop traps with `FuelExhausted`. It
  cannot stall the UI, the market engine or other studies.
- **Bulk transfer.** Bars cross the boundary as five contiguous `f64` columns (open, high, low,
  close, volume) in one copy per run. Order flow, book, tape, open interest and liquidation data
  are copied the same way and only when declared.
- **Transactional.** A run that errors or panics changes nothing: no state, output, drawing or
  alert is committed partly.
- **Incremental.** The runtime recalculates only the changed range and keeps the script's state
  between live updates. State is transient. Settings, dependencies and the implementation
  revision are what restore a study after a restart.

Data and drawing limits: 8 secondary series, 2 lower-timeframe series, 8 sessions, 32 book levels,
2,048 recent trades, 512 tape levels, 8 liquidation venues, 32 log lines of 256 bytes per run.
Per project: 256 KiB of source, 128 diagnostics, a 4 MiB artifact, 64 projects per user.

## Where the data comes from

- **Bars** come from the canonical series that `MarketEngine` owns. A script never opens a
  provider session. Its declared dependencies become leases in the engine's one demand registry.
- **Order flow** is exact only where aggressor-tagged trades are held: the runtime keeps up to
  65,536 trades or eight minutes. For older bars the buy and sell split is estimated from where
  the bar closed in its range, so a scripted CVD or delta is exact for recent bars and an
  estimate for history. See `aggregate_order_flow_columns` in `src/wasm_runtime.rs`.
- **Liquidations and open interest** exist only where a provider supplies them. Today that means
  the crypto feeds (Binance, Bybit, OKX). On other feeds those modules return no data.
- **Other timeframes and symbols** are resolved through the same engine. A confirmed-only
  request never reads a forming bar, so a script cannot repaint from the future.

## Running scripts in the app

- **Study Editor.** Create from a template, edit with Rust syntax highlighting, find, and snippet
  buttons, and build with Build & Save. Preview Test runs the script on built-in fixtures
  (uptrend, range, volatility spike, gap recovery) without opening any provider session. Add to
  chart attaches it, Revert restores the last working build, and projects can be duplicated,
  exported as an integrity-checked bundle and imported.
- **Indicator menu.** Scripts appear under My Scripts with Edit. Published scripts from other
  users appear under Community.
- **Chart.** A script is a study like any other: its settings dialog, legend, colors and alerts
  work the same, and it restores with the workspace.

## Publishing and the community catalog

Scripts can be published from the Study Editor as public or private. The service is the Scripts
API at `scripts-api.aeristerminal.com` (code in the sibling website repository, under
`infra/lambda/community_scripts`).

- Publishing needs a signed-in account. The publisher identity (user ID and display name) comes
  from the signed-in user's token and never from the request.
- A version is immutable. A new version needs the publisher and the expected current version.
  A user can hold at most 50 published scripts. Sizes are bounded (source 256 KiB, name 96 bytes,
  short title 32, description 2,000, changelog 1,000, up to 8 tags).
- The server stores and serves source text only. It never compiles or runs a script. Every install
  and update is downloaded as Rust source, checked against its SHA-256 and compiled on the user's
  machine in the same sandbox.
- Installed scripts are checked for new versions, and the legend offers an update.
- A script published by an Aeris account carries `official: true`, set by the server from its list
  of official publisher IDs and shown as the "Aeris" chip. The name "Aeris" and its variants are
  reserved: other accounts cannot publish under them.

## Rules that must keep holding

- `MarketEngine` stays the only market-demand owner. Studies do not open provider sessions or
  keep canonical market or account state.
- A script never loads as a native library and never receives operating-system authority.
- Aeris Charts owns rendering and geometry. Studies use their own object identities and never
  see chart or GPUI handles. New capabilities are generic SDK primitives, never a special case
  for one indicator.
- Compiler and test work is bounded, cancellable and off the UI thread.
- State, outputs, drawings, tables, text, requests, alerts and queues stay bounded, and overflow
  is rejected deterministically.
- Panics and errors never leave partial state, output, drawings or alerts.
- Hard gaps stay explicit. Sub-second time is never truncated. A calculation that depends on the
  time takes it from the run's context, never from the system clock.
- Recursive indicators do not rescan or convert the whole history on each live update.
- Where Aeris Charts has a shared formula, built-in studies and the SDK use that one source.
- `implementation_revision` changes only when persisted settings, dependency meaning, output order
  or formula meaning changes incompatibly. See [`readme.md`](readme.md) for the restore policy.

## Tests that guard this

- `crates/study_sdk/tests/` covers the native surface and the Pine-class composite corpus.
- `crates/study_sdk/src/wasm_runtime.rs` and `sandbox.rs` test fuel exhaustion, memory growth,
  denied imports, ABI mismatch and 1,000-bar execution within budget.
- `study_editor_store.rs` tests the static checks, compile diagnostics, restart restore from
  `last_good.wasm` and tampered-bundle rejection.
- The Scripts API tests are in the website repository: `infra/lambda/community_scripts/index.test.mjs`.
