# Aeris Design System (`CSS.md`)

This is the **single source of truth** for the Aeris design system — tokens, usage rules, and
component styles — used everywhere (website, desktop app, or any other client). There are no
separate platform or website CSS files and no dedicated per-target tokens.

When any stylesheet or component disagrees with this file, **this file wins**: fix the
implementation to match. Always keep `CSS.md`, `styles.css`, and `index.html` in sync.

---

## 1. Tokenized Palette (Copy & Paste Verbatim)

Copy this entire `:root` and `.dark` palette as-is. Do not rename, remove, override, or invent
tokens outside this block.

```css
/* ======================================================================
   AERIS DESIGN SYSTEM — TOKENIZED PALETTE
   Light is the base theme (:root). Dark applies inside .dark or [data-theme="dark"].
   Any token omitted from .dark keeps its light value in both themes.
   ====================================================================== */

:root {
  /* Surfaces */
  --surface-primary: #ffffff;
  --surface-secondary: #f5f5f5;
  --bg-page-body: #dedede;
  --overlay: transparent;
  --page-background: var(--bg-page-body);

  /* Borders */
  --border-width: 1px;
  --border-primary: #c3c3c3;
  --border-primary-hover: #9b9b9b;
  --border-secondary: #c3c3c3;
  --border-secondary-hover: #a3a3a3;

  /* Text */
  --text-primary: #222222;
  --text-secondary: #646465;
  --text-tertiary: #b8b8b8;
  --text-dim: #808080;
  --text-inverse: #ffffff;
  --text-positive: var(--positive);
  --text-negative: var(--negative);
  --text-danger: var(--text-negative);
  --text-warning: #ff6900;

  /* Interaction fills */
  --hover-bg: #f2f2f2;
  --active-bg: #ebebeb;
  --hover-bg-secondary: #e8e8e8;
  --active-bg-secondary: #dedede;
  --disabled-bg: #f0f0f0;

  /* Primary and focus */
  --primary: #2563eb;
  --primary-hover: color-mix(in srgb, var(--primary) 80%, transparent);
  --primary-active: #0050b2;
  --primary-disabled: color-mix(in srgb, var(--primary) 30%, var(--surface-primary));
  --primary-disabled-foreground: color-mix(in srgb, var(--primary) 65%, var(--surface-primary));
  --primary-subtle: color-mix(in srgb, var(--primary) 12%, var(--surface-primary));
  --ring-primary: var(--primary);

  /* Danger and warning */
  --danger: var(--negative);
  --danger-hover: color-mix(in srgb, var(--danger) 90%, black);
  --danger-disabled: color-mix(in srgb, var(--danger) 25%, var(--surface-primary));
  --danger-disabled-foreground: color-mix(in srgb, var(--danger) 65%, var(--surface-primary));
  --danger-ring: color-mix(in srgb, var(--danger) 25%, var(--surface-primary));
  --danger-foreground: var(--text-inverse);
  --warning: #ff6900;
  --warning-hover: #e05c00;
  --warning-foreground: var(--text-inverse);
  --warning-subtle: color-mix(in srgb, var(--warning) 12%, var(--surface-primary));

  /* Inverse button */
  --button-inverse-bg: #0b110d;
  --button-inverse-text: var(--text-inverse);
  --button-inverse-hover: #252d2b;

  /* Tones */
  --tone-stone: #6b6b68;
  --tone-blue: #1f6fc1;
  --tone-gold: #9a6200;
  --tone-violet: #7a3fc4;

  /* Positive and negative */
  --positive: #089981;
  --positive-subtle: color-mix(in srgb, var(--positive) 12%, var(--surface-primary));
  --negative: #F7525F;
  --negative-subtle: color-mix(in srgb, var(--negative) 12%, var(--surface-primary));

  /* Feature palette */
  --indigo: #615fff;
  --indigo-subtle: color-mix(in srgb, var(--indigo) 12%, var(--surface-primary));
  --purple: #ad46ff;
  --purple-subtle: color-mix(in srgb, var(--purple) 12%, var(--surface-primary));

  /* Color choices */
  --swatch-gray: #6b7280;
  --swatch-blue: #335cff;
  --swatch-orange: #ff7a45;
  --swatch-red: var(--negative);
  --swatch-green: var(--text-positive);
  --swatch-amber: #f5a623;
  --swatch-violet: #7c4dff;
  --swatch-sky: #45b8f2;
  --swatch-default: var(--swatch-blue);
  --session-plan-level: #f5a623;

  /* Radius */
  --radius-xs: 1px;
  --radius-sm: 2px;
  --radius-df: 4px;
  --radius-lg: 4px;
  --radius-xl: 6px;
  --radius-full: 9999px;
}

.dark,
[data-theme="dark"] {
  color-scheme: dark;
  --overlay: #00000099;

  /* Surfaces */
  --surface-primary: #141414;
  --surface-secondary: #2e2e2e;
  --bg-page-body: #232323;
  --page-background: var(--bg-page-body);

  /* Borders */
  --border-primary: #333333;
  --border-primary-hover: #444444;
  --border-secondary: #555555;
  --border-secondary-hover: #666666;

  /* Text */
  --text-primary: #eeeeee;
  --text-secondary: #b5b5b5;
  --text-tertiary: #5c5c5c;
  --text-dim: #8c8c8c;
  --text-warning: #ffb86a;

  /* Interaction fills */
  --hover-bg: #272727;
  --active-bg: #2e2e2e;
  --hover-bg-secondary: #3b3b3b;
  --active-bg-secondary: #444444;
  --disabled-bg: #1e1e1e;

  /* Primary and focus */
  --primary-disabled: color-mix(in srgb, var(--primary) 35%, var(--surface-primary));
  --primary-disabled-foreground: color-mix(in srgb, var(--primary) 65%, white);
  --primary-subtle: color-mix(in srgb, var(--primary) 22%, var(--surface-primary));

  /* Danger and warning */
  --danger-hover: color-mix(in srgb, var(--danger) 85%, white);
  --danger-disabled: color-mix(in srgb, var(--danger) 35%, var(--surface-primary));
  --danger-disabled-foreground: color-mix(in srgb, var(--danger) 70%, var(--surface-primary));
  --danger-ring: color-mix(in srgb, var(--danger) 45%, var(--surface-primary));
  --warning-hover: #ff7b1f;
  --warning-subtle: color-mix(in srgb, var(--warning) 20%, var(--surface-primary));

  /* Inverse button */
  --button-inverse-bg: #ffffff;
  --button-inverse-text: #000000;
  --button-inverse-hover: #eeeeee;

  /* Tones */
  --tone-stone: #858582;
  --tone-blue: #68a5df;
  --tone-gold: #d4a65a;
  --tone-violet: #b48ae6;

  /* Positive and negative */
  --positive-subtle: color-mix(in srgb, var(--positive) 20%, var(--surface-primary));
  --negative-subtle: color-mix(in srgb, var(--negative) 20%, var(--surface-primary));

  /* Feature palette */
  --indigo-subtle: color-mix(in srgb, var(--indigo) 20%, var(--surface-primary));
  --purple-subtle: color-mix(in srgb, var(--purple) 20%, var(--surface-primary));
}
```

### How to read the palette

- **Naming**: Tokens follow `--group-role[-state]` (e.g. `--border-secondary-hover`). Non-CSS
  targets keep the exact same words and change only casing (Rust `border_secondary_hover`, JS
  `borderSecondaryHover`). Never rename tokens per platform.
- **Themes**: Light is the base (`:root`). Dark applies inside any `.dark` or `[data-theme="dark"]` container (`<html class="dark">` or always-dark sections). A token absent from `.dark` has the same value in both themes.
- **Derived values**: `color-mix(in srgb, A p%, B)` mixes `p%` of `A` with `B` in sRGB (`transparent` as `B` means `A` at `p%` opacity). Non-CSS targets must compute the exact same result — never approximate with a different shade.
- **References**: `var(--token)` resolves to that token's value in the active theme.

---

## 2. Critical Rules (Read Before Building Anything)

1. **Zero literal values.** Never write hard-coded hex colors, rgba tints, pixel radii, or border
   widths in UI code, inline styles, or config. Always use a token from Section 1. If a state truly
   has no token, add it to Section 1 first.
2. **Never invent or rename tokens.** Do not create `--accent*` (it is `--primary*`), do not create
   `--border-divider*` (use `--border-primary`), do not create `--radius-2xl` or `--radius-circle`
   (use `--radius-xl` / `--radius-full`), and do not create `-subtle` hover fills.
3. **Borders are always `1px` (`--border-width`), and there are no shadows.** No drop shadows on
   cards, buttons, menus, popovers, or dialogs. Hierarchy comes from surface contrast and 1px
   borders alone.
4. **Match every surface with its own border and interaction fills.**
   - On `--surface-primary`: use `--border-primary` (hover: `--border-primary-hover`), `--hover-bg`,
     and `--active-bg`.
   - On `--surface-secondary`: use `--border-secondary` (hover: `--border-secondary-hover`),
     `--hover-bg-secondary`, and `--active-bg-secondary`.
   - **Controls inside a `--surface-secondary` surface** (e.g. a Cancel button inside a secondary
     dialog, or menu rows inside a popover) must use secondary variants/fills (`.button-secondary`,
     `--hover-bg-secondary`, `--active-bg-secondary`), not primary-surface controls.
   - **Nested visuals** inside a `--surface-secondary` card (charts, tiles, chips, inner boxes) sit
     on `--surface-primary` so they separate cleanly from the card.
5. **Dividers are borders — always `--border-primary`.** Every horizontal rule, separator, list
   divider, table row border, and header/footer hairline uses `--border-primary`. Never add a
   separate divider token.
6. **Hover strengthens borders; never removes them.** In both themes, `-hover` border tokens have
   higher contrast against their surface than rest borders.
7. **Keyboard focus is always a `1px` `--ring-primary` edge.** Focus turns the control's `1px`
   border (or a `1px` inset outline when borderless) to `--ring-primary`. No glow, no blur, no
   thicker focus ring (except invalid fields, which use the `3px` `--danger-ring`).
8. **Typography: Only 2 font weights.** Regular (`400`) for body text; Medium (`500`) for headings
   and emphasis. See Section 3.
9. **Icons default to `--text-secondary`, turn `--text-primary` on hover/active, and use
   `--text-tertiary` when disabled.** See Section 4.
10. **Motion.** Color, background, and border changes transition over `150ms`. Under
    `prefers-reduced-motion: reduce`, transitions and animations are effectively instant (`0.01ms`).

---

## 3. Typography & Text Hierarchy

Desktop pages, buttons and tabs use the bundled Manrope family. Numeric readouts enable
tabular figures. Inter remains the base font for inputs and menus.

### Font Weights — Strictly 2 Weights Only

- **Regular (`400`)** — body text, paragraphs, descriptions, captions, table cells, inputs,
  numeric/tabular values, menu labels, and supporting copy.
- **Medium (`500`)** — headings, titles, sub-headings, card titles, form labels, buttons, tabs,
  badges, active nav items, and inline emphasis (`<b>`, `<strong>`).
- **Never use** Light (`300`), Semibold (`600`), Bold (`700`), Extrabold (`800`), or Black (`900`).

### Text Color Roles

Never use pure `#000000` or pure `#ffffff` for primary UI text.

| Token | Light | Dark | Exact Usage |
|---|---|---|---|
| `--text-primary` | `#222222` | `#eeeeee` | Main headings, titles, sub-headings, primary body copy, labels, inputs, prices, badges, active tabs/nav, hovered/active icons & menu rows. |
| `--text-secondary` | `#646465` | `#b5b5b5` | Supporting descriptions, subtitles, captions, placeholders, inactive tabs/nav items, **default icons**, and **resting menu items (icon + text)**. |
| `--text-dim` | `#808080` | `#8c8c8c` | Small metadata labels, dates, bylines, and unselected segmented controls. |
| `--text-tertiary` | `#b8b8b8` | `#5c5c5c` | **Disabled text**, **disabled icons**, keyboard shortcuts in menus, and chart axis labels. |
| `--text-inverse` | `#ffffff` | `#ffffff` | Text and icons on `--primary` fills. |
| `--text-positive` | `var(--positive)` | `var(--positive)` | Gains, positive KPIs, success alerts/tags, `$0` free prices, order book mid price. |
| `--text-negative` | `var(--negative)` | `var(--negative)` | Losses, negative KPIs, error tags/alerts. |
| `--text-danger` | `var(--text-negative)` | `var(--text-negative)` | Destructive menu items, danger text buttons, inline form validation errors. |
| `--text-warning` | `#ff6900` | `#ffb86a` | Warning alerts, tags, and warning copy. |

---

## 4. Icons

Every neutral icon across the UI (standalone icon tiles, toolbar icons, icons inside neutral
buttons, dropdown chevrons, steppers, nav icons, and menu row icons) follows one strict rule in
both themes:

| State | Icon Color | Background / Border (when interactive) |
|---|---|---|
| **Default (rest)** | `var(--text-secondary)` | `--surface-primary` + `--border-primary` (or transparent if ghost/row) |
| **Hover** | `var(--text-primary)` | `--hover-bg` (`--hover-bg-secondary` on secondary surface) + `--border-primary-hover` |
| **Active / Selected** | `var(--text-primary)` | `--active-bg` (`--active-bg-secondary` on secondary surface) + `--border-primary-hover` |
| **Disabled** | `var(--text-tertiary)` | Full opacity (`opacity: 1`) — exact same color as disabled text, `cursor: not-allowed` |

- **Exception (colored / inverse / danger fills)**: Icons inside `.button-primary`,
  `.button-primary-hollow`, `.button-danger`, `.button-inverse`, `.text-text-danger`,
  `.ui-menu-item-danger`, or `.status-tint` alerts/tags inherit `currentColor` so they always match
  their surface's paired text token.
- **Never stack `opacity: 0.4` on `--text-tertiary`** for disabled icons — that double-dims the
  icon and crushes it into `#000000` on OLED displays.

---

## 5. Buttons & Links

Seven button variants, and no others. All buttons share: `1px` (`--border-width`) border,
`--radius-df` (`4px`) corners, `150ms` transitions, no shadow, Medium (`500`) label weight, and
`--ring-primary` border on `:focus-visible`.

| Variant | Rest | Hover | Press / Open | Disabled | Use For |
|---|---|---|---|---|---|
| `default` | `--surface-primary`, `--border-primary`, `--text-primary` | `--border-primary-hover`, `--hover-bg` | `--border-primary-hover`, `--active-bg` | Variant at `opacity: 0.4` | Normal actions on `--surface-primary` |
| `secondary` | `--surface-secondary`, `--border-secondary`, `--text-primary` | `--border-secondary-hover`, `--hover-bg-secondary` | `--border-secondary-hover`, `--active-bg-secondary` | Variant at `opacity: 0.4` | Secondary actions, or actions inside `--surface-secondary` containers (e.g. Cancel in a secondary dialog) |
| `inverse` | `--button-inverse-bg` fill & border, `--button-inverse-text` | Hollow: transparent fill, `--text-primary` text & border | Same as hover | Variant at `opacity: 0.4` | High-contrast CTAs (Download, plan buttons) |
| `primary` | `--primary` fill, transparent border, `--text-inverse` | `--primary-hover` fill | `--primary-active` fill | `opacity: 1`, transparent border, `--primary-disabled` fill, `--primary-disabled-foreground` text | Primary CTAs, market Buy |
| `primary-hollow` | `--primary` fill & border, `--text-inverse` | Hollow: transparent fill, `--primary` text & border | Hollow: transparent fill, `--primary-active` text & border | `opacity: 1`, transparent border, `--primary-disabled` fill, `--primary-disabled-foreground` text | Primary CTAs that go hollow on hover |
| `danger` | `--danger` fill, transparent border, `--danger-foreground` | `--danger-hover` fill | `--danger-hover` fill | `opacity: 1`, transparent border, `--danger-disabled` fill, `--danger-disabled-foreground` text | Destructive confirmations, market Sell |
| `ghost` | Transparent fill & border, `--text-primary` | `--hover-bg` fill | `--active-bg` fill | Variant at `opacity: 0.4` | Toolbars, icon actions, inline danger text buttons |

### Button Sizes

| Size | Height | Horizontal Padding | Font Size | Icon Size |
|---|---|---|---|---|
| `sm` | `24px` | `8px` | `12px` | `14px` |
| `default` | `28px` | `10px` | `14px` | `14px` |
| `lg` | `32px` | `12px` | `14px` | `16px` |
| `icon-sm` / `icon` / `icon-lg` | `24` / `28` / `32px` square | `0` | — | `14` / `14` / `16px` |

### Critical Button Rules

- Desktop buttons with an enabled primary or secondary surface fill use a vertical gradient.
  Blend `--text-inverse` over the fill at the top (76% light, 13% dark) and `--text-secondary`
  at 10% at the bottom. Sidebar tool buttons use `--radius-xl`. The account and clock
  selectors use `--radius-full`.

- In Chart settings, use compact secondary pills for color values and dropdown triggers.
  Use `--radius-full`, 28px height, 8px horizontal padding and regular 12px text.
  Color and dropdown controls are 104px wide. Eight-digit hex values use 11px text and 4px
  padding to keep the alpha channel visible. Sidebar tabs retain `--radius-df`.

- **Disabled cursor & hover guard**: Never put `pointer-events: none` on disabled buttons or inputs.
  Always set `cursor: not-allowed` and guard all `:hover` and `:active` rules with `:not(:disabled)`
  so hovering a disabled button shows the `not-allowed` cursor without changing its look.
- **Disabled icon-only neutral buttons**: Keep `opacity: 1` and set `color: var(--text-tertiary)` so
  the disabled icon matches disabled text cleanly.
- **Neutral button icons**: Inside `default`, `secondary`, and `ghost` buttons (excluding danger
  ghost), `<svg>` icons start at `--text-secondary` and switch to `--text-primary` on hover, press,
  `aria-expanded="true"`, or `aria-pressed="true"`.
- **Links (`.ui-link`)** are text, not a button variant: `--primary` at rest, `--primary-hover` +
  dotted underline on hover, `--primary-active` on press, `--primary-disabled-foreground` +
  `cursor: not-allowed` when disabled.

---

## 6. Dropdowns, Menus & Popovers

- **Container (`.ui-popover`, `.ui-menu`)**: `--surface-secondary` fill, `--border-secondary` `1px`
  border, `--radius-xl` (`6px`) corners, no shadow. Split menu groups/panels with `--border-primary`.
- **Menu rows (`.ui-menu-item`, icon + label)**:
  - **Rest**: both text AND icon sit on `--text-secondary` (`svg` uses `currentColor`).
  - **Hover / Focus**: `--hover-bg-secondary` fill and both text AND icon turn `--text-primary`.
  - **Active press**: `--active-bg-secondary` fill and `--text-primary`.
  - **Checked (`aria-checked="true"`)**: `--text-primary` text and checkmark.
  - **Disabled (`aria-disabled="true"` / `:disabled`)**: both text AND icon sit on `--text-tertiary`
    with `cursor: not-allowed`, no hover fill, and skipped by keyboard/click handlers.
  - **Danger (`.ui-menu-item-danger`)**: `--text-danger` on both text and icon.
  - **Row corners**: `--radius-df` (`4px`). **Shortcuts**: `--text-tertiary`. **Group labels**:
    `--text-secondary`, Regular (`400`), `12px`.

---

## 7. Tabs, Navigation & Segmented Controls

- **Track tabs (`.ui-tabs-normal`)**: Pill track (`--radius-full`) on `--surface-primary` with a
  `--border-primary` border and `2px` padding.
  - Inactive tab: transparent fill & border, `--text-secondary` text.
  - Hover / press on inactive tab: `--hover-bg` / `--active-bg` fill, `--text-primary` text.
  - Active tab (`aria-selected="true"`): **matches default buttons' active state** — `--active-bg`
    fill, `--border-primary-hover` border, `--text-primary` text.
- **Underline tabs (`.ui-tabs`)**: `1px` `--border-primary` bottom rule. Inactive tabs are
  `--text-secondary`, hover/active tabs are `--text-primary`, active tab draws a `1px` `--primary`
  bottom border.
- **Sidebar / list navigation (icon + label)**: Inactive items sit on `--text-secondary`; hover and
  active items turn `--text-primary` with `--hover-bg` (`--hover-bg-secondary` when inside a
  `--surface-secondary` sidebar), and active items switch to Medium (`500`).
- **Segmented controls**: `--border-primary` frame, `4px` padding, `--radius-df`; selected segment
  uses `--active-bg` + `--text-primary`, unselected segments use `--text-dim` turning
  `--text-primary` on hover.

---

## 8. Cards, Dialogs, Inputs & Tooltips

- **Cards**:
  - Primary cards (pricing cards, inner tiles): `--surface-primary` + `--border-primary`.
  - Secondary / raised cards (bento, provider, link cards): `--surface-secondary` +
    `--border-secondary` (or `--border-primary` on bento/provider) strengthening to `-hover` on
    hover; inner tiles sit on `--surface-primary`.
  - Standard card radius is `--radius-xl` (`6px`); pricing cards may use `0` radius.
- **Dialogs**:
  - Primary dialog: `--surface-primary` + `--border-primary`, Cancel uses `.button-default`.
  - Secondary dialog: `--surface-secondary` + `--border-secondary`, Cancel uses `.button-secondary`.
- **Form inputs & selects**:
  - Sit on `--surface-secondary` with `--border-secondary` (hover: `--border-secondary-hover`),
    `--radius-df` (`4px`), `--text-primary` value, `--text-secondary` placeholder, and
    `--ring-primary` focus border.
  - Invalid (`aria-invalid="true"`): `--danger` border + `3px` `--danger-ring` halo (overrides
    focus outline).
  - Disabled: `--disabled-bg` fill, `--text-tertiary` text & icon, `cursor: not-allowed`.
- **Tooltips (`.ui-tooltip`)**:
  - Strictly **inverse** of the active theme's primary surface and primary text, **no border**, and
    **`--radius-df` (`4px`)** corners:
    - Light theme: `#141414` background, `#eeeeee` text.
    - Dark theme: `#ffffff` background, `#222222` text.

---

## 9. Alerts, Tags, Tones & Trading Actions

- **Alerts & tags (`.status-tint`)**: Set `--status-fill` directly to the matching `-subtle` token
  (`--positive-subtle`, `--warning-subtle`, `--negative-subtle`, `--indigo-subtle`,
  `--purple-subtle`: `12%` mix in light, `20%` mix in dark) paired with its text token
  (`--text-positive`, `--text-warning`, `--text-negative`, `--indigo`, `--purple`). Keep text and
  icons at full opacity, with **no border**.
- **Tones (`--tone-stone`, `--tone-blue`, `--tone-gold`, `--tone-violet`)**: Standalone color
  tokens that resolve into text, badges, or tier labels (e.g. plan tiers resolve to these tones;
  `$0` free prices resolve directly to `--text-positive`).
- **Buy & Sell are actions, not data**: A market Buy is always the `primary` button; a market Sell
  is always the `danger` button.

---

## 10. Order Book & Footprint

Both components share one bar treatment and use existing tokens only (no dedicated order book or
footprint tokens):

- **Depth bars**: Flat `--positive` (bids / buys) and `--negative` (asks / sells) at `0.6` opacity,
  no borders, no gradients, square corners, `2px` row gap.
- **Numbers**: `--text-primary` at full opacity for all prices, sizes, totals, and footprint
  volumes. Order book mid price uses `--text-positive`.
- **Buy / sell ratio strip**: Uses `.status-tint` with `--positive-subtle` + `--text-positive` and
  `--negative-subtle` + `--text-negative`.
- **What may differ**: Row height, bar length scale, padding, font size, and bar anchor side (order
  book anchors right; footprint anchors from the center price column). Colors, opacity, corners,
  gaps, and text tokens never change.

---

## 11. Complete Token Reference

### Surfaces

| Token | Light | Dark | Use |
|---|---|---|---|
| `--surface-primary` | `#ffffff` | `#141414` | Primary cards, inner tiles inside secondary cards. |
| `--surface-secondary` | `#f5f5f5` | `#2e2e2e` | Raised cards, sidebars, panels, dialogs, popovers, menus, inputs, secondary buttons. |
| `--bg-page-body` | `#dedede` | `#232323` | Base page color. |
| `--page-background` | `var(--bg-page-body)` | `var(--bg-page-body)` | Page canvas visible between panels and behind components. |
| `--overlay` | `transparent` | `#00000099` | Dark overlay. |

### Borders

| Token | Light | Dark | Use |
|---|---|---|---|
| `--border-width` | `1px` | `1px` | Every border. Always `1px`. |
| `--border-primary` | `#c3c3c3` | `#333333` | Edge of anything on `surface-primary` and all dividers, separators, and list rules. |
| `--border-primary-hover` | `#9b9b9b` | `#444444` | Hover / active / open state of a `border-primary` edge. |
| `--border-secondary` | `#c3c3c3` | `#555555` | Edge of anything on `surface-secondary` (secondary buttons, inputs, menus, dialogs, link cards). |
| `--border-secondary-hover` | `#a3a3a3` | `#666666` | Hover / active / open state of a `border-secondary` edge. |

### Interaction Fills

| Token | Light | Dark | Use |
|---|---|---|---|
| `--hover-bg` | `#f2f2f2` | `#272727` | Hover fill on `surface-primary` (buttons, tabs, icon tiles, rows). |
| `--active-bg` | `#ebebeb` | `#2e2e2e` | Press / open / active fill on `surface-primary` (and active track tab). |
| `--hover-bg-secondary` | `#e8e8e8` | `#3b3b3b` | Hover fill on `surface-secondary` (secondary buttons, menu rows, sidebar nav). |
| `--active-bg-secondary` | `#dedede` | `#444444` | Press / open / active fill on `surface-secondary`. |
| `--disabled-bg` | `#f0f0f0` | `#1e1e1e` | Fill of disabled inputs and locked form controls. |

### Primary & Focus

| Token | Light | Dark | Use |
|---|---|---|---|
| `--primary` | `#2563eb` | `#2563eb` | Brand blue: primary buttons, links, active underline tab, highlights. |
| `--primary-hover` | `color-mix(in srgb, var(--primary) 80%, transparent)` | `color-mix(in srgb, var(--primary) 80%, transparent)` | Hover fill of `primary` buttons; link hover. |
| `--primary-active` | `#0050b2` | `#0050b2` | Pressed fill of `primary` buttons; pressed `primary-hollow`; link press. |
| `--primary-disabled` | `color-mix(in srgb, var(--primary) 30%, var(--surface-primary))` | `color-mix(in srgb, var(--primary) 35%, var(--surface-primary))` | Disabled fill for `primary` and `primary-hollow` buttons. |
| `--primary-disabled-foreground` | `color-mix(in srgb, var(--primary) 65%, var(--surface-primary))` | `color-mix(in srgb, var(--primary) 65%, white)` | Text on disabled `primary` / `primary-hollow` buttons; disabled links. |
| `--primary-subtle` | `color-mix(in srgb, var(--primary) 12%, var(--surface-primary))` | `color-mix(in srgb, var(--primary) 22%, var(--surface-primary))` | Subtle primary background tint. |
| `--ring-primary` | `var(--primary)` | `var(--primary)` | Keyboard focus border / `1px` inset outline. |

### Danger & Warning

| Token | Light | Dark | Use |
|---|---|---|---|
| `--danger` | `var(--negative)` | `var(--negative)` | Danger button fill, invalid-field border. |
| `--danger-hover` | `color-mix(in srgb, var(--danger) 90%, black)` | `color-mix(in srgb, var(--danger) 85%, white)` | Danger button hover/active. |
| `--danger-disabled` | `color-mix(in srgb, var(--danger) 25%, var(--surface-primary))` | `color-mix(in srgb, var(--danger) 35%, var(--surface-primary))` | Disabled danger button fill. |
| `--danger-disabled-foreground` | `color-mix(in srgb, var(--danger) 65%, var(--surface-primary))` | `color-mix(in srgb, var(--danger) 70%, var(--surface-primary))` | Text on disabled danger fill. |
| `--danger-ring` | `color-mix(in srgb, var(--danger) 25%, var(--surface-primary))` | `color-mix(in srgb, var(--danger) 45%, var(--surface-primary))` | `3px` invalid-field halo. |
| `--danger-foreground` | `#ffffff` | `#ffffff` | Text on danger fill. |
| `--warning` | `#ff6900` | `#ff6900` | Warning fills and indicators. |
| `--warning-hover` | `#e05c00` | `#ff7b1f` | Hover of warning fill. |
| `--warning-foreground` | `#ffffff` | `#ffffff` | Text on warning fill. |
| `--warning-subtle` | `color-mix(in srgb, var(--warning) 12%, var(--surface-primary))` | `color-mix(in srgb, var(--warning) 20%, var(--surface-primary))` | Warning alert/tag background. |

### Inverse Button

| Token | Light | Dark | Use |
|---|---|---|---|
| `--button-inverse-bg` | `#0b110d` | `#ffffff` | Inverse button rest fill and border. |
| `--button-inverse-text` | `#ffffff` | `#000000` | Text on inverse fill. |
| `--button-inverse-hover` | `#252d2b` | `#eeeeee` | Reserved (`.button-inverse` goes hollow on hover). |

### Tones, Positive / Negative & Feature Palette

| Token | Light | Dark | Use |
|---|---|---|---|
| `--tone-stone` | `#6b6b68` | `#858582` | Neutral stone tone (resolve to text/badges). |
| `--tone-blue` | `#1f6fc1` | `#68a5df` | Blue tone (resolve to text/badges). |
| `--tone-gold` | `#9a6200` | `#d4a65a` | Warm gold tone (resolve to text/badges). |
| `--tone-violet` | `#7a3fc4` | `#b48ae6` | Violet tone (resolve to text/badges). |
| `--positive` | `#089981` | `#089981` | Positive / gain / bid bar. |
| `--positive-subtle` | `color-mix(in srgb, var(--positive) 12%, var(--surface-primary))` | `color-mix(in srgb, var(--positive) 20%, var(--surface-primary))` | Positive alert/tag/ratio background. |
| `--negative` | `#F7525F` | `#F7525F` | Negative / loss / ask bar. |
| `--negative-subtle` | `color-mix(in srgb, var(--negative) 12%, var(--surface-primary))` | `color-mix(in srgb, var(--negative) 20%, var(--surface-primary))` | Negative alert/tag/ratio background. |
| `--indigo` | `#615fff` | `#615fff` | Feature tone. |
| `--indigo-subtle` | `color-mix(in srgb, var(--indigo) 12%, var(--surface-primary))` | `color-mix(in srgb, var(--indigo) 20%, var(--surface-primary))` | Feature subtle fill. |
| `--purple` | `#ad46ff` | `#ad46ff` | Feature tone. |
| `--purple-subtle` | `color-mix(in srgb, var(--purple) 12%, var(--surface-primary))` | `color-mix(in srgb, var(--purple) 20%, var(--surface-primary))` | Feature subtle fill. |

### Color Choices (Same in Both Themes)

| Token | Value | Use |
|---|---|---|
| `--swatch-gray` | `#6b7280` | Swatch choice. |
| `--swatch-blue` | `#335cff` | Swatch choice. |
| `--swatch-orange` | `#ff7a45` | Swatch choice. |
| `--swatch-red` | `var(--negative)` | Swatch choice. |
| `--swatch-green` | `var(--text-positive)` | Swatch choice. |
| `--swatch-amber` | `#f5a623` | Swatch choice. |
| `--swatch-violet` | `#7c4dff` | Swatch choice. |
| `--swatch-sky` | `#45b8f2` | Swatch choice. |
| `--swatch-default` | `var(--swatch-blue)` | Default starting swatch. |
| `--session-plan-level` | `#f5a623` | Session-plan chart level line. |

### Radius (Same in Both Themes — 6 Tokens Only)

| Token | Value | Use |
|---|---|---|
| `--radius-xs` | `1px` | Chart bar tops. |
| `--radius-sm` | `2px` | Small chart marks (not candles — candle bodies are square). |
| `--radius-df` | `4px` | Default radius everywhere: buttons, inputs, tooltips, segmented controls, menu rows, icon tiles. |
| `--radius-lg` | `4px` | Inner tiles, chart tiles, inset windows. |
| `--radius-xl` | `6px` | Cards, panels, menus, popovers, dialogs, product windows. |
| `--radius-full` | `9999px` | Pills, dots, avatars, toggle tracks, and track tabs (track + each tab). |

---

## 12. Base & Component CSS

Use this directly alongside the tokenized palette from Section 1.

```css
/* Base rules */
*, ::before, ::after { box-sizing: border-box; }
body {
  background: var(--page-background);
  color: var(--text-primary);
  font-weight: 400;
  -webkit-font-smoothing: antialiased;
  -moz-osx-font-smoothing: grayscale;
  font-synthesis: none;
}
b, strong { font-weight: 500; }
:focus-visible { outline: var(--border-width) solid var(--ring-primary); outline-offset: calc(var(--border-width) * -1); }
[aria-invalid="true"] { border-color: var(--danger); box-shadow: 0 0 0 3px var(--danger-ring); }
[aria-invalid="true"]:focus-visible { outline: none; }
::selection { background: color-mix(in srgb, var(--primary) 30%, transparent); }
html { scrollbar-width: thin; scrollbar-color: var(--text-secondary) var(--surface-primary); }
@media (prefers-reduced-motion: reduce) {
  *, ::before, ::after { transition-duration: 0.01ms !important; animation-duration: 0.01ms !important; }
}

/* On --surface-secondary, map hover/active interaction fills to the secondary surface tokens. */
:is(.ui-menu, .button-secondary, input.bg-surface-secondary) {
  --hover-bg: var(--hover-bg-secondary);
  --active-bg: var(--active-bg-secondary);
}

/* Alerts, tags, and buy/sell ratio strip: flat -subtle fill, full-opacity text/icons, no border. */
.status-tint,
.book-ratio-bid,
.book-ratio-ask {
  background-color: var(--status-fill);
}

/* Tooltips: inverse of the active theme's primary surface and primary text, no border, --radius-df. */
.ui-tooltip {
  background-color: #141414;
  color: #eeeeee;
  border: 0;
  border-radius: var(--radius-df);
}
:is(.dark, [data-theme="dark"]) .ui-tooltip {
  background-color: #ffffff;
  color: #222222;
}

/* Popovers & dropdown menus: --surface-secondary fill, --border-secondary edge, --radius-xl. */
.ui-popover {
  background-color: var(--surface-secondary);
  color: var(--text-primary);
  border: var(--border-width) solid var(--border-secondary);
}
.ui-menu {
  display: flex;
  flex-direction: column;
  padding: 4px;
  border-radius: var(--radius-xl);
  font-size: 14px;
  line-height: 20px;
}
.ui-menu-label {
  padding: 4px 10px;
  color: var(--text-secondary);
  font-size: 12px;
  font-weight: 400;
  line-height: 16px;
}
.ui-menu-item {
  display: flex;
  align-items: center;
  gap: 8px;
  min-height: 32px;
  padding: 4px 10px;
  border-radius: var(--radius-df);
  color: var(--text-secondary);
  cursor: pointer;
  user-select: none;
  transition: color 150ms, background-color 150ms;
}
.ui-menu-item svg { color: currentColor; flex-shrink: 0; }
.ui-menu-item:hover:not([aria-disabled="true"]):not(:disabled),
.ui-menu-item:focus:not([aria-disabled="true"]):not(:disabled) {
  background-color: var(--hover-bg);
  color: var(--text-primary);
}
.ui-menu-item:active:not([aria-disabled="true"]):not(:disabled) {
  background-color: var(--active-bg);
  color: var(--text-primary);
}
.ui-menu-item[aria-checked="true"] { color: var(--text-primary); }
.ui-menu-item[aria-disabled="true"],
.ui-menu-item:disabled {
  color: var(--text-tertiary);
  cursor: not-allowed;
}
.ui-menu-item-danger,
.ui-menu-item-danger svg,
.ui-menu-item-danger:hover svg,
.ui-menu-item-danger:hover:not([aria-disabled="true"]),
.ui-menu-item-danger:focus:not([aria-disabled="true"]) { color: var(--text-danger); }
.ui-menu-shortcut { margin-left: auto; color: var(--text-tertiary); font-size: 12px; }
.ui-menu-separator { height: var(--border-width); margin: 4px 0; background-color: var(--border-primary); }

/* Tabs: underline (.ui-tabs) and track pill (.ui-tabs-normal). */
.ui-tabs { background: linear-gradient(var(--border-primary), var(--border-primary)) bottom / 100% var(--border-width) no-repeat; }
.ui-tab { color: var(--text-secondary); border-bottom: var(--border-width) solid transparent; font-weight: 500; }
.ui-tab:hover:not([aria-selected="true"]),
.ui-tab:active:not([aria-selected="true"]) { color: var(--text-primary); }
.ui-tab[aria-selected="true"] { border-bottom-color: var(--primary); color: var(--text-primary); }

.ui-tabs-normal {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 2px;
  border: var(--border-width) solid var(--border-primary);
  border-radius: var(--radius-full);
  background-color: var(--surface-primary);
}
.ui-tab-normal {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  height: 24px;
  padding: 0 8px;
  border: var(--border-width) solid transparent;
  border-radius: var(--radius-full);
  background-color: transparent;
  color: var(--text-secondary);
  font-size: 12px;
  font-weight: 500;
  line-height: 14px;
  white-space: nowrap;
  transition: color 150ms, background-color 150ms, border-color 150ms;
}
.ui-tab-normal:hover:not([aria-selected="true"]) { background-color: var(--hover-bg); color: var(--text-primary); }
.ui-tab-normal:active:not([aria-selected="true"]) { background-color: var(--active-bg); color: var(--text-primary); }
.ui-tab-normal[aria-selected="true"] {
  border-color: var(--border-primary-hover);
  background-color: var(--active-bg);
  color: var(--text-primary);
}

/* Buttons: seven variants (default, secondary, inverse, primary, primary-hollow, danger, ghost) and sizes. */
.button {
  display: inline-flex;
  flex-shrink: 0;
  align-items: center;
  justify-content: center;
  gap: 6px;
  height: 28px;
  padding: 0 10px;
  border: var(--border-width) solid transparent;
  border-radius: var(--radius-df);
  font-size: 14px;
  font-weight: 500;
  line-height: 16px;
  white-space: nowrap;
  user-select: none;
  cursor: pointer;
  transition: color 150ms, background-color 150ms, border-color 150ms;
}
.button svg { flex-shrink: 0; width: 14px; height: 14px; pointer-events: none; }
.button:focus-visible { border-color: var(--ring-primary); outline: none; }
.button:disabled { opacity: 0.4; cursor: not-allowed; }

.button-sm { gap: 4px; height: 24px; padding: 0 8px; font-size: 12px; line-height: 14px; }
.button-lg { height: 32px; padding: 0 12px; }
.button-lg svg { width: 16px; height: 16px; }
.button-icon-sm, .button-icon, .button-icon-lg { padding: 0; }
.button-icon-sm { width: 24px; height: 24px; }
.button-icon { width: 28px; height: 28px; }
.button-icon-lg { width: 32px; height: 32px; }

.button-default { border-color: var(--border-primary); background: var(--surface-primary); color: var(--text-primary); }
.button-default:hover:not(:disabled) { border-color: var(--border-primary-hover); background: var(--hover-bg); }
.button-default:active:not(:disabled), .button-default[aria-expanded="true"]:not(:disabled) { border-color: var(--border-primary-hover); background: var(--active-bg); }

.button-secondary { border-color: var(--border-secondary); background: var(--surface-secondary); color: var(--text-primary); }
.button-secondary:hover:not(:disabled) { border-color: var(--border-secondary-hover); background: var(--hover-bg-secondary); }
.button-secondary:active:not(:disabled), .button-secondary[aria-expanded="true"]:not(:disabled) { border-color: var(--border-secondary-hover); background: var(--active-bg-secondary); }

.button-inverse { border-color: var(--button-inverse-bg); background: var(--button-inverse-bg); color: var(--button-inverse-text); }
.button-inverse:hover:not(:disabled), .button-inverse:active:not(:disabled) { border-color: var(--text-primary); background: transparent; color: var(--text-primary); }

.button-primary { background: var(--primary); color: var(--text-inverse); }
.button-primary:hover:not(:disabled) { background: var(--primary-hover); }
.button-primary:active:not(:disabled) { background: var(--primary-active); }
.button-primary:disabled { opacity: 1; border-color: transparent; background: var(--primary-disabled); color: var(--primary-disabled-foreground); }

.button-primary-hollow { border-color: var(--primary); background: var(--primary); color: var(--text-inverse); }
.button-primary-hollow:hover:not(:disabled) { border-color: var(--primary); background: transparent; color: var(--primary); }
.button-primary-hollow:active:not(:disabled) { border-color: var(--primary-active); background: transparent; color: var(--primary-active); }
.button-primary-hollow:disabled { opacity: 1; border-color: transparent; background: var(--primary-disabled); color: var(--primary-disabled-foreground); }

.button-danger { background: var(--danger); color: var(--danger-foreground); }
.button-danger:hover:not(:disabled), .button-danger:active:not(:disabled) { background: var(--danger-hover); }
.button-danger:disabled { opacity: 1; border-color: transparent; background: var(--danger-disabled); color: var(--danger-disabled-foreground); }

.button-ghost { background: transparent; color: var(--text-primary); }
.button-ghost:hover:not(:disabled) { background: var(--hover-bg); }
.button-ghost:active:not(:disabled), .button-ghost[aria-expanded="true"]:not(:disabled) { background: var(--active-bg); }

/* Neutral button icons: --text-secondary at rest, --text-primary on hover/active, --text-tertiary when disabled. */
:is(.button-default, .button-secondary, .button-ghost):not(.text-text-danger) svg { color: var(--text-secondary); transition: color 150ms; }
:is(.button-default, .button-secondary, .button-ghost):not(.text-text-danger):is(:hover, :active, [aria-expanded="true"], [aria-pressed="true"]):not(:disabled) svg { color: var(--text-primary); }
:is(.button-default, .button-secondary, .button-ghost):not(.text-text-danger):disabled svg { color: currentColor; }
:is(.button-default, .button-secondary, .button-ghost):not(.text-text-danger):is(.button-icon-sm, .button-icon, .button-icon-lg):disabled { opacity: 1; color: var(--text-tertiary); }

/* Links */
.ui-link { display: inline-flex; align-items: center; gap: 6px; height: 28px; padding: 0 2px; border: var(--border-width) solid transparent; border-radius: var(--radius-df); background: transparent; color: var(--primary); font-size: 14px; font-weight: 500; line-height: 16px; cursor: pointer; transition: color 150ms; }
.ui-link:hover:not(:disabled) { color: var(--primary-hover); }
.ui-link:hover:not(:disabled) .ui-link-label { text-decoration: underline dotted; text-underline-offset: 3px; }
.ui-link:active:not(:disabled) { color: var(--primary-active); }
.ui-link:disabled { color: var(--primary-disabled-foreground); cursor: not-allowed; }
.ui-link:focus-visible { border-color: var(--ring-primary); outline: none; }

/* Order book & footprint */
:is(.order-book, .footprint) .book-bar { position: absolute; opacity: 0.6; }
:is(.order-book, .footprint) [data-book-side="bid"] .book-bar { background: var(--positive); }
:is(.order-book, .footprint) [data-book-side="ask"] .book-bar { background: var(--negative); }

.order-book [data-book-side] > * { position: relative; display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); align-items: center; height: 24px; padding: 0 12px; font-variant-numeric: tabular-nums; }
.order-book .book-price, .order-book .book-size, .order-book .book-total { position: relative; }
.order-book .book-size, .order-book .book-total { text-align: right; }
.order-book .book-bar { top: 1px; bottom: 1px; right: 0; transition: width 300ms; }
.order-book :is(.book-price, .book-size, .book-total) { color: var(--text-primary); }
.order-book .book-mid { color: var(--text-positive); }
.book-ratio-bid { --status-fill: var(--positive-subtle); color: var(--text-positive); }
.book-ratio-ask { --status-fill: var(--negative-subtle); color: var(--text-negative); }

.footprint { color: var(--text-primary); font-variant-numeric: tabular-nums; }
.footprint > * { display: grid; grid-template-columns: 1fr 1fr; gap: 2px; height: 20px; margin-bottom: 2px; }
.footprint [data-book-side] { position: relative; display: flex; align-items: center; }
.footprint [data-book-side] > :not(.book-bar) { position: relative; }
.footprint [data-book-side="ask"] { justify-content: flex-end; padding-right: 4px; }
.footprint [data-book-side="bid"] { padding-left: 4px; }
.footprint .book-bar { top: 0; bottom: 0; }
.footprint [data-book-side="ask"] .book-bar { right: 0; }
.footprint [data-book-side="bid"] .book-bar { left: 0; }
```
