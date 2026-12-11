# Platform CSS

The Aeris design system for the **Platform (native desktop app)** only: every token it uses, its value in both themes, and the rules for using them. Everything in this file applies to the platform. Do not use it for the website: the website has its own file, `website-CSS.md`.

This file follows `CSS.md`, the shared specification. When `CSS.md` changes, update this file and its CSS to match.

## Changing the design system

- Values the user supplies are the source of truth. Apply them exactly as given, keeping token
  names and values; don't rewrite or supplement them.
- Change `CSS.md` first, then update this file and the CSS at the end of it to match.
- Design system changes are made in this repository only; no other repository needs an update.

## How to read this file

- **Token names** are written as CSS custom properties, `--group-role[-state]`, for example
  `--border-secondary-hover`. Other platforms keep the same words and change only the casing:
  Rust `theme.colors.border_secondary_hover`, JavaScript `borderSecondaryHover`. Never rename a token
  per platform.
- **Themes.** Light is the base theme. Dark applies inside any element with the `dark` class. A token missing
  from the dark column has the same value in both themes.
- **Derived values** use CSS `color-mix(in srgb, A p%, B)`: p% of color A mixed with color B in
  sRGB. `transparent` as B means A at p% opacity. Platforms without `color-mix` must compute the same
  result and must not pick a different shade.
- **References** such as `var(--accent)` mean "the current value of that token in the same theme".

## Rules

1. **Use tokens, never literal values.** No hard-coded color, alpha tint, radius, border width or
   font in UI code, inline styles or configuration. If a state has no token, add the token here
   first, then implement it.
2. **Don't invent or rename tokens** outside this file.
3. **Surfaces pair with their own borders.** Anything on `surface-primary` uses `border-primary`;
   anything on `surface-secondary` uses `border-secondary`. Hairline rules and list rows use
   `border-divider`.
4. **Hover makes a border stronger, never weaker.** In both themes, every `-hover` border token is
   higher contrast against its surface than the rest token. Hover never removes a border.
5. **Press and open states** reuse the hover border (or `active-bg` for borderless controls).
   Nothing else changes on press.
6. **Focus.** Keyboard focus turns the control's 1px border (or a 1px inset outline when there is no
   border) `ring-primary`. No glow, no thicker ring.
7. **No shadows** on cards, buttons, menus or dialogs.
8. **Borders are always `border-width` (1px).**
9. **Text roles.** `text-primary` for content, `text-secondary` for supporting copy, `text-tertiary`
    for icons and disabled text, `text-dim` for small labels. The light theme's `text-primary` is
    a dark charcoal, not pure black; the dark theme's is `#eeeeee`, not pure white. App content text uses `text-default`.
10. **Pair fills with their text token:** `accent` with `text-inverse`, `danger` with
    `danger-foreground`, `positive-subtle` with `text-positive`, `negative-subtle` with
    `text-negative`.
11. **Market colors.** `positive` is bullish, `negative` is bearish (text: `text-positive` /
    `text-negative`). Never `accent` or `danger`.
12. **Buy and sell are actions, not data.** A market buy is the `accent` button and a market sell
    is the `danger` button.
13. **`surface-backdrop`** paints the desktop workspace gaps between panels.
14. **Motion.** Color changes transition over 150ms. With `prefers-reduced-motion: reduce`, all
    transitions are effectively instant.

## Tokens

### Surfaces

| Token | Light | Dark | Use |
|---|---|---|---|
| `--surface-primary` | `#ffffff` | `#000000` | Page background. Pricing cards, inputs' page, inner tiles inside secondary cards. |
| `--surface-secondary` | `#eeeeee` | `#0c0c0c` | Raised cards (bento, provider, link cards), panels, secondary buttons. |
| `--surface-control` | `#f5f6f7` | `#191917` | Active segment of a segmented control (billing switch, theme switch). |
| `--surface-backdrop` | `#e5e5e5` | `#262626` | The workspace gaps between panels. |

### Borders

| Token | Light | Dark | Use |
|---|---|---|---|
| `--border-width` | `1px` | `1px` | Every border. Always 1px. |
| `--border-primary` | `#c3c3c3` | `#333333` | Edge of anything on `surface-primary`: pricing cards, default buttons, segmented controls. |
| `--border-primary-hover` | `#9b9b9b` | `#444444` | Hover / open state of a `border-primary` edge. Always stronger than rest. |
| `--border-secondary` | `#c3c3c3` | `#555555` | Edge of anything on `surface-secondary`: secondary buttons, link cards. |
| `--border-secondary-hover` | `#8a8a8a` | `#888888` | Hover / open state of a `border-secondary` edge. |
| `--border-divider` | `#dddddd` | `#222222` | Hairline rules: header and footer rules, list rows, FAQ rows, bento card edges. |
| `--border-divider-hover` | `#b8b8b8` | `#333333` | Hover state of a `border-divider` edge (bento cards). |
| `--border-divider-strong` | `#c3c3c3` | `#444444` | Stronger rule inside a card (the pricing card's count row). |

### Text

| Token | Light | Dark | Use |
|---|---|---|---|
| `--text-primary` | `#262521` | `#eeeeee` | Headings, body copy, labels, prices. Never pure black or white. |
| `--text-secondary` | `#707776` | `#aaaaaa` | Descriptions, captions, supporting copy. |
| `--text-tertiary` | `#999999` | `#777777` | Icons beside text, axis labels, disabled text. |
| `--text-dim` | `#8d9092` | `#777777` | Small labels and inactive controls (unselected segments, dates, bylines). |
| `--text-default` | `#262521` | `#c1c1c1` | App content text. |
| `--text-inverse` | `#ffffff` | `#ffffff` | Text on `accent` fills. |
| `--text-positive` | `#1f8a5e` | `#3cc981` | Gains, positive KPIs, success chips. |
| `--text-negative` | `#f23645` | `#f23645` | Losses. |
| `--text-danger` | `var(--danger)` | `#ffa2a2` | Error text. |
| `--text-warning` | `#ff6900` | `#ffb86a` | Warning text. |

### Interaction fills

| Token | Light | Dark | Use |
|---|---|---|---|
| `--hover-bg` | `#f2f2f2` | `#272727` | Hover fill of ghost buttons, menu rows and nav links on `surface-primary`. |
| `--active-bg` | `#ebebeb` | `#2e2e2e` | Pressed / open fill of the same. |
| `--hover-bg-subtle` | `color-mix(in srgb, var(--hover-bg) 50%, var(--surface-primary))` | `color-mix(in srgb, var(--hover-bg) 50%, var(--surface-primary))` | Hover / press fill of the `default` button. Lighter than `hover-bg` so the hover border stays dominant. |
| `--hover-bg-secondary` | `#dcdcdc` | `#262626` | Hover fill of rows on `surface-secondary` layers (menus). |
| `--active-bg-secondary` | `#d0d0d0` | `#303030` | Pressed / open fill of the same. |
| `--hover-bg-secondary-subtle` | `color-mix(in srgb, var(--hover-bg-secondary) 50%, var(--surface-secondary))` | `color-mix(in srgb, var(--hover-bg-secondary) 50%, var(--surface-secondary))` | Hover / press fill of the `secondary` button. Subtler than `hover-bg-secondary` so the hover border stays dominant. |
| `--disabled-bg` | `#f7f7f7` | `#161616` | Fill of any disabled control. |

### Accent and focus

| Token | Light | Dark | Use |
|---|---|---|---|
| `--accent` | `#0066ff` | `#0066ff` | Brand blue: accent buttons, links, highlights. |
| `--accent-hover` | `color-mix(in srgb, var(--accent) 80%, transparent)` | `color-mix(in srgb, var(--accent) 80%, transparent)` | Hover fill of accent buttons; link hover. |
| `--accent-active` | `#0050b2` | `#0050b2` | Pressed fill of accent buttons; link press. |
| `--accent-disabled` | `color-mix(in srgb, var(--accent) 30%, var(--surface-primary))` | `color-mix(in srgb, var(--accent) 35%, var(--surface-primary))` | Disabled accent fill. |
| `--accent-disabled-foreground` | `color-mix(in srgb, var(--accent) 65%, var(--surface-primary))` | `color-mix(in srgb, var(--accent) 65%, white)` | Text on a disabled accent fill. |
| `--accent-subtle` | `color-mix(in srgb, var(--accent) 12%, var(--surface-primary))` | `color-mix(in srgb, var(--accent) 22%, var(--surface-primary))` | Faint accent tint behind accent content. |
| `--ring-primary` | `var(--accent)` | `var(--accent)` | Keyboard focus. Every focused control's border (or 1px outline) turns this color. |

### Danger and warning

| Token | Light | Dark | Use |
|---|---|---|---|
| `--danger` | `#f7525f` | `#f7525f` | Danger button fill, invalid-field border. |
| `--danger-hover` | `#e5404d` | `#f96a75` | Danger button hover (darker in light, lighter in dark). |
| `--danger-disabled` | `#ffc9c9` | `#6b3135` | Disabled danger fill. |
| `--danger-disabled-foreground` | `#ffa2a2` | `#d0646c` | Text on a disabled danger fill. |
| `--danger-ring` | `#ffc9c9` | `#c10007` | 3px halo around an invalid field. |
| `--danger-foreground` | `#ffffff` | `#ffffff` | Text on a danger fill. |
| `--warning` | `#ff6900` | `#ff6900` | Flatten action and warning fills. |
| `--warning-hover` | `#e05c00` | `#ff7b1f` | Hover of a warning fill. |
| `--warning-foreground` | `#ffffff` | `#ffffff` | Text on a warning fill. |
| `--warning-subtle` | `#ffedd4` | `#7e2a0c` | Warning callout background. |

### Inverse button and pricing

| Token | Light | Dark | Use |
|---|---|---|---|
| `--button-inverse-bg` | `#0b110d` | `#ffffff` | Inverse button fill: the other theme's primary surface. |
| `--button-inverse-text` | `#ffffff` | `#000000` | Text on the inverse fill. |
| `--button-inverse-hover` | `#252d2b` | `#eeeeee` | Reserved. The inverse button goes hollow on hover instead (see Buttons). |
| `--text-plan-free` | `#6b6b68` | `#858582` | Free plan name. |
| `--text-plan-plus` | `#1f6fc1` | `#68a5df` | Plus plan name. |
| `--text-plan-pro` | `#9a6200` | `#d4a65a` | Pro plan name. |
| `--text-plan-ultra` | `#7a3fc4` | `#b48ae6` | Ultra plan name. |
| `--text-plan-price-free` | `#007d54` | `#00c987` | The `$0` price. |

### Positive and negative

| Token | Light | Dark | Use |
|---|---|---|---|
| `--positive` | `#55b891` | `#55b891` | Bullish. |
| `--positive-subtle` | `#e5f8ef` | `#142a21` | Bullish, subtle fill. |
| `--negative` | `#b95d6f` | `#b95d6f` | Bearish. |
| `--negative-subtle` | `#f6e3e7` | `#2e171c` | Bearish, subtle fill. |

### Chart

| Token | Light | Dark | Use |
|---|---|---|---|
| `--crosshair` | `#a8a8a8` | `#494949` | Chart crosshair line. |

### Accent palette

| Token | Light | Dark | Use |
|---|---|---|---|
| `--indigo` | `#615fff` | `#615fff` | Feature tone. |
| `--indigo-subtle` | `#e0e7ff` | `#312c85` |  |
| `--purple` | `#ad46ff` | `#ad46ff` | Feature tone. |
| `--purple-subtle` | `#f3e8ff` | `#59168b` |  |

### Native neutral fill

| Token | Light | Dark | Use |
|---|---|---|---|
| `--button-fill` | `#161616` | `#d6d6d6` | Neutral fill. Not one of the six button variants. |
| `--button-fill-hover` | `#2e2e2e` | `#c2c2c2` |  |
| `--button-fill-active` | `#454545` | `#adadad` |  |
| `--button-fill-foreground` | `#eeeeee` | `#282828` |  |
| `--button-fill-subtle` | `#f2f2f2` | `#1d1d1d` |  |

### Color choices (same in both themes)

| Token | Light | Dark | Use |
|---|---|---|---|
| `--swatch-gray` | `#6b7280` | `#6b7280` |  |
| `--swatch-blue` | `#335cff` | `#335cff` |  |
| `--swatch-orange` | `#ff7a45` | `#ff7a45` |  |
| `--swatch-red` | `#fb3748` | `#fb3748` |  |
| `--swatch-green` | `#18b66a` | `#18b66a` |  |
| `--swatch-amber` | `#f5a623` | `#f5a623` |  |
| `--swatch-violet` | `#7c4dff` | `#7c4dff` |  |
| `--swatch-sky` | `#45b8f2` | `#45b8f2` |  |
| `--swatch-default` | `var(--swatch-blue)` | `var(--swatch-blue)` | The swatch a new color choice starts with. |
| `--session-plan-level` | `#f5a623` | `#f5a623` | Session-plan chart level line. |

### Radius (same in both themes)

| Token | Value | Use |
|---|---|---|
| `--radius-xs` | `1px` | Chart bar tops. |
| `--radius-sm` | `2px` | Small chart marks. Not used on candles: candle bodies are square. |
| `--radius-df` | `3px` | The default radius. Use it almost everywhere: buttons, inputs, chips, segmented controls, menu rows. |
| `--radius-lg` | `4px` | Inner tiles, chart tiles, inset windows. |
| `--radius-xl` | `6px` | Cards, panels, menus, dialogs, product windows. |
| `--radius-2xl` | `10px` | Hero product frame. |
| `--radius-full` | `9999px` | Pills, toggle tracks, and track tabs (the track and each tab). |
| `--radius-circle` | `50%` | Dots, avatars, round icons. |

Typography is not part of the platform CSS: the app sets its own fonts.

## Buttons

Six variants, and no others. All share: `border-width` border, `radius-df` corners, a 150ms color
transition, no shadow, `ring-primary` border on keyboard focus. A disabled button has a transparent
border, `disabled-bg` fill and `text-tertiary` text, and ignores the pointer (accent and danger use
their own disabled tokens, below).

| Variant | Rest | Hover | Press / open | Disabled | Use for |
|---|---|---|---|---|---|
| `default` | `surface-primary` fill, `border-primary` border, `text-primary` text | border `border-primary-hover`, fill `hover-bg-subtle` | border `border-primary-hover`, fill `hover-bg-subtle` | shared disabled | Normal actions |
| `secondary` | `surface-secondary` fill, `border-secondary` border, `text-primary` text | border `border-secondary-hover`, fill `hover-bg-secondary-subtle` | border `border-secondary-hover`, fill `hover-bg-secondary-subtle` | shared disabled | Secondary actions such as Sign in, selected tabs |
| `inverse` | `button-inverse-bg` fill and border, `button-inverse-text` text | hollow: transparent fill, `text-primary` text and border | same as hover | shared disabled | Main calls to action such as Download and plan buttons |
| `accent` | `accent` fill, transparent border, `text-inverse` text | fill `accent-hover` | fill `accent-active` | `accent-disabled` fill, `accent-disabled-foreground` text | Accent calls to action (hero Download), market buy |
| `danger` | `danger` fill, transparent border, `danger-foreground` text | fill `danger-hover` | fill `danger-hover` | `danger-disabled` fill, `danger-disabled-foreground` text | Destructive confirmations and market sell |
| `ghost` | transparent fill and border, `text-primary` text | fill `hover-bg` | fill `active-bg` | shared disabled | Menus, toolbars, unselected tabs |

Sizes (height, horizontal padding, text size):

| Size | Height | Padding | Text |
|---|---|---|---|
| `sm` | 24px | 8px | 12px |
| `default` | 28px | 10px | 14px |
| `lg` | 32px | 12px | 14px |
| `icon-sm` / `icon` / `icon-lg` | 24 / 28 / 32px square | none | none |

Segmented controls (billing switch, theme switch) are not buttons: a `border-primary` frame with
4px padding at `radius-df`; the selected segment is `surface-control` with `text-primary` text, the
others `text-dim`, turning `text-primary` on hover.

## Order book and footprint

The order book and the footprint chart are built the same way. They share one bar configuration and
the same text token. Only sizing differs (see "What may differ"). This covers every order book (the
panel and the chart indicator) and every footprint chart in the app.

There are no order book or footprint tokens. Every part uses an existing token, chosen per theme
where noted.

### Shared bars

Buy volume uses the bid bar, sell volume uses the ask bar: order book bids and footprint buy cells
are drawn identically, and so are order book asks and footprint sell cells.

| Part | Light | Dark |
|---|---|---|
| Bid / buy bar | `positive` fill at opacity 0.8, `border-width` border in `positive` | same as light |
| Ask / sell bar | `#ffacbf` fill at opacity 0.8, `border-width` border in `#ffacbf` | `negative` fill at opacity 0.8, `border-width` border in `negative` |
| Number on a bar | `text-primary` | same as light |

Bars have square corners (no radius), a 2px gap between rows, and no fade or gradient. The opacity
applies to the bar fill only; borders and text stay at full opacity. The light ask colour `#ffacbf` is
the one literal value in either chart, and it applies only to these bars: bearish candles and falling
indicators use `negative` in both themes.

### Text

| Chart | Text |
|---|---|
| Order book | Size `text-primary`; total `text-primary` at opacity 0.45; price `text-secondary`; mid price `text-positive` |
| Footprint | `text-primary` for every number (buy and sell volumes, price labels). No other text token and no opacity |

### What may differ

Row height, bar length scale, padding, font size and where a bar is anchored (the order book anchors
bars on the right edge; the footprint anchors buy and sell bars on either side of the price's centre
line). Nothing else: colours, opacity, borders, corners, gaps and text tokens stay as above.

## Base rules

- `box-sizing: border-box` everywhere.
- Page background `surface-primary`, body text `text-default`, antialiased.
- Focus: `:focus-visible` draws a 1px `ring-primary` outline inset by 1px.
- Text selection: `accent` at 30% opacity.
- Unstyled form fields: `border-secondary` border on `surface-secondary`, placeholder
  `text-secondary`, `ring-primary` focus.
- Scrollbars: thin, `text-secondary` thumb on a `surface-primary` track, `radius-full` thumb.

## CSS

The complete platform stylesheet: tokens, base rules, buttons, and the order book and footprint. Copy it as is.

```css
/* ======================================================================
   AERIS DESIGN SYSTEM: PLATFORM CSS (native desktop app only)
   Follows CSS.md. Do not use this file on the website: use the Website CSS.
   Contents: tokens (no typography: the app sets its own fonts), base rules, buttons, and the
   order book and footprint style, which every order book (component and indicator) and every
   footprint chart in the app uses.
   ====================================================================== */

:root {
  /* Surfaces */
  --surface-primary: #ffffff;
  --surface-secondary: #eeeeee;
  --surface-control: #f5f6f7;
  --surface-backdrop: #e5e5e5;

  /* Borders */
  --border-width: 1px;
  --border-primary: #c3c3c3;
  --border-primary-hover: #9b9b9b;
  --border-secondary: #c3c3c3;
  --border-secondary-hover: #8a8a8a;
  --border-divider: #dddddd;
  --border-divider-hover: #b8b8b8;
  --border-divider-strong: #c3c3c3;

  /* Text */
  --text-primary: #262521;
  --text-secondary: #707776;
  --text-tertiary: #999999;
  --text-dim: #8d9092;
  --text-default: #262521;
  --text-inverse: #ffffff;
  --text-positive: #1f8a5e;
  --text-negative: #f23645;
  --text-danger: var(--danger);
  --text-warning: #ff6900;

  /* Interaction fills */
  --hover-bg: #f2f2f2;
  --active-bg: #ebebeb;
  --hover-bg-subtle: color-mix(in srgb, var(--hover-bg) 50%, var(--surface-primary));
  --hover-bg-secondary: #dcdcdc;
  --active-bg-secondary: #d0d0d0;
  --hover-bg-secondary-subtle: color-mix(in srgb, var(--hover-bg-secondary) 50%, var(--surface-secondary));
  --disabled-bg: #f7f7f7;

  /* Accent and focus */
  --accent: #0066ff;
  --accent-hover: color-mix(in srgb, var(--accent) 80%, transparent);
  --accent-active: #0050b2;
  --accent-disabled: color-mix(in srgb, var(--accent) 30%, var(--surface-primary));
  --accent-disabled-foreground: color-mix(in srgb, var(--accent) 65%, var(--surface-primary));
  --accent-subtle: color-mix(in srgb, var(--accent) 12%, var(--surface-primary));
  --ring-primary: var(--accent);

  /* Danger and warning */
  --danger: #f7525f;
  --danger-hover: #e5404d;
  --danger-disabled: #ffc9c9;
  --danger-disabled-foreground: #ffa2a2;
  --danger-ring: #ffc9c9;
  --danger-foreground: #ffffff;
  --warning: #ff6900;
  --warning-hover: #e05c00;
  --warning-foreground: #ffffff;
  --warning-subtle: #ffedd4;

  /* Inverse button and pricing */
  --button-inverse-bg: #0b110d;
  --button-inverse-text: #ffffff;
  --button-inverse-hover: #252d2b;
  --text-plan-free: #6b6b68;
  --text-plan-plus: #1f6fc1;
  --text-plan-pro: #9a6200;
  --text-plan-ultra: #7a3fc4;
  --text-plan-price-free: #007d54;

  /* Positive and negative */
  --positive: #55b891;
  --positive-subtle: #e5f8ef;
  --negative: #b95d6f;
  --negative-subtle: #f6e3e7;

  /* Chart */
  --crosshair: #a8a8a8;

  /* Accent palette */
  --indigo: #615fff;
  --indigo-subtle: #e0e7ff;
  --purple: #ad46ff;
  --purple-subtle: #f3e8ff;

  /* Native neutral fill */
  --button-fill: #161616;
  --button-fill-hover: #2e2e2e;
  --button-fill-active: #454545;
  --button-fill-foreground: #eeeeee;
  --button-fill-subtle: #f2f2f2;

  /* Color choices */
  --swatch-gray: #6b7280;
  --swatch-blue: #335cff;
  --swatch-orange: #ff7a45;
  --swatch-red: #fb3748;
  --swatch-green: #18b66a;
  --swatch-amber: #f5a623;
  --swatch-violet: #7c4dff;
  --swatch-sky: #45b8f2;
  --swatch-default: var(--swatch-blue);
  --session-plan-level: #f5a623;

  /* Radius */
  --radius-xs: 1px;
  --radius-sm: 2px;
  --radius-df: 3px;
  --radius-lg: 4px;
  --radius-xl: 6px;
  --radius-2xl: 10px;
  --radius-full: 9999px;
  --radius-circle: 50%;
}

.dark {
  /* Surfaces */
  --surface-primary: #000000;
  --surface-secondary: #0c0c0c;
  --surface-control: #191917;
  --surface-backdrop: #262626;

  /* Borders */
  --border-primary: #333333;
  --border-primary-hover: #444444;
  --border-secondary: #555555;
  --border-secondary-hover: #888888;
  --border-divider: #222222;
  --border-divider-hover: #333333;
  --border-divider-strong: #444444;

  /* Text */
  --text-primary: #eeeeee;
  --text-secondary: #aaaaaa;
  --text-tertiary: #777777;
  --text-dim: #777777;
  --text-default: #c1c1c1;
  --text-positive: #3cc981;
  --text-danger: #ffa2a2;
  --text-warning: #ffb86a;

  /* Interaction fills */
  --hover-bg: #272727;
  --active-bg: #2e2e2e;
  --hover-bg-secondary: #262626;
  --active-bg-secondary: #303030;
  --disabled-bg: #161616;

  /* Accent and focus */
  --accent-disabled: color-mix(in srgb, var(--accent) 35%, var(--surface-primary));
  --accent-disabled-foreground: color-mix(in srgb, var(--accent) 65%, white);
  --accent-subtle: color-mix(in srgb, var(--accent) 22%, var(--surface-primary));

  /* Danger and warning */
  --danger-hover: #f96a75;
  --danger-disabled: #6b3135;
  --danger-disabled-foreground: #d0646c;
  --danger-ring: #c10007;
  --warning-hover: #ff7b1f;
  --warning-subtle: #7e2a0c;

  /* Inverse button and pricing */
  --button-inverse-bg: #ffffff;
  --button-inverse-text: #000000;
  --button-inverse-hover: #eeeeee;
  --text-plan-free: #858582;
  --text-plan-plus: #68a5df;
  --text-plan-pro: #d4a65a;
  --text-plan-ultra: #b48ae6;
  --text-plan-price-free: #00c987;

  /* Positive and negative */
  --positive-subtle: #142a21;
  --negative-subtle: #2e171c;

  /* Chart */
  --crosshair: #494949;

  /* Accent palette */
  --indigo-subtle: #312c85;
  --purple-subtle: #59168b;

  /* Native neutral fill */
  --button-fill: #d6d6d6;
  --button-fill-hover: #c2c2c2;
  --button-fill-active: #adadad;
  --button-fill-foreground: #282828;
  --button-fill-subtle: #1d1d1d;
}

/* Base rules */
*, ::before, ::after { box-sizing: border-box; }
body {
  background: var(--surface-primary);
  color: var(--text-default);
  -webkit-font-smoothing: antialiased;
  -moz-osx-font-smoothing: grayscale;
}
:focus-visible { outline: var(--border-width) solid var(--ring-primary); outline-offset: calc(var(--border-width) * -1); }
[aria-invalid="true"] { border-color: var(--danger); box-shadow: 0 0 0 3px var(--danger-ring); }
[aria-invalid="true"]:focus-visible { outline: none; }
::selection { background: color-mix(in srgb, var(--accent) 30%, transparent); }
html { scrollbar-width: thin; scrollbar-color: var(--text-secondary) var(--surface-primary); }
@media (prefers-reduced-motion: reduce) {
  *, ::before, ::after { transition-duration: 0.01ms !important; animation-duration: 0.01ms !important; }
}

/* Buttons: six variants (default, secondary, inverse, accent, danger, ghost) and sizes. */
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
  line-height: 16px;
  white-space: nowrap;
  user-select: none;
  cursor: pointer;
  transition: color 150ms, background-color 150ms, border-color 150ms;
}
.button svg { flex-shrink: 0; width: 14px; height: 14px; pointer-events: none; }
.button:focus-visible { border-color: var(--ring-primary); outline: none; }
.button:disabled {
  pointer-events: none;
  border-color: transparent;
  background: var(--disabled-bg);
  color: var(--text-tertiary);
}

/* Sizes: sm 24px / 8px / 12px, default 28px / 10px / 14px, lg 32px / 12px / 14px, icon squares. */
.button-sm { gap: 4px; height: 24px; padding: 0 8px; font-size: 12px; line-height: 14px; }
.button-lg { height: 32px; padding: 0 12px; }
.button-lg svg { width: 16px; height: 16px; }
.button-icon-sm, .button-icon, .button-icon-lg { padding: 0; }
.button-icon-sm { width: 24px; height: 24px; }
.button-icon { width: 28px; height: 28px; }
.button-icon-lg { width: 32px; height: 32px; }

.button-default { border-color: var(--border-primary); background: var(--surface-primary); color: var(--text-primary); }
.button-default:hover, .button-default:active, .button-default[aria-expanded="true"] { border-color: var(--border-primary-hover); background: var(--hover-bg-subtle); }

.button-secondary { border-color: var(--border-secondary); background: var(--surface-secondary); color: var(--text-primary); }
.button-secondary:hover, .button-secondary:active, .button-secondary[aria-expanded="true"] { border-color: var(--border-secondary-hover); background: var(--hover-bg-secondary-subtle); }

.button-inverse { border-color: var(--button-inverse-bg); background: var(--button-inverse-bg); color: var(--button-inverse-text); }
.button-inverse:hover, .button-inverse:active { border-color: var(--text-primary); background: transparent; color: var(--text-primary); }

.button-accent { background: var(--accent); color: var(--text-inverse); }
.button-accent:hover { background: var(--accent-hover); }
.button-accent:active { background: var(--accent-active); }
.button-accent:disabled { background: var(--accent-disabled); color: var(--accent-disabled-foreground); }

.button-danger { background: var(--danger); color: var(--danger-foreground); }
.button-danger:hover, .button-danger:active { background: var(--danger-hover); }
.button-danger:disabled { background: var(--danger-disabled); color: var(--danger-disabled-foreground); }

.button-ghost { background: transparent; color: var(--text-primary); }
.button-ghost:hover { background: var(--hover-bg); }
.button-ghost:active, .button-ghost[aria-expanded="true"] { background: var(--active-bg); }

/* ORDER BOOK AND FOOTPRINT. Use for every order book (the order book component and the order book
   indicator) and every footprint chart in the desktop app. Both share the bar rules below; only
   sizing (row height, padding, font size, bar anchor) may differ. No order book or footprint tokens.
   Markup:
     .order-book > [data-book-side="ask" | "bid"] > row; each row holds .book-bar (the bar, width
       from the running total), .book-price, .book-size and .book-total. Asks are listed bottom-up.
     .footprint > row (one per price) > [data-book-side="ask"] (sell cell) + [data-book-side="bid"]
       (buy cell); each cell holds .book-bar (width from its volume) and the volume number. */

/* Shared bars: square corners, 1px border at full opacity, flat fill at 0.8 opacity on the fill only.
   Bid / buy: --positive in both themes. Ask / sell: #ffacbf in light, --negative in dark. */
:is(.order-book, .footprint) .book-bar { position: absolute; border: var(--border-width) solid; }
:is(.order-book, .footprint) .book-bar::before { content: ""; position: absolute; inset: 0; opacity: 0.8; }
:is(.order-book, .footprint) [data-book-side="bid"] .book-bar { border-color: var(--positive); }
:is(.order-book, .footprint) [data-book-side="bid"] .book-bar::before { background: var(--positive); }
:is(.order-book, .footprint) [data-book-side="ask"] .book-bar { border-color: #ffacbf; }
:is(.order-book, .footprint) [data-book-side="ask"] .book-bar::before { background: #ffacbf; }
.dark :is(.order-book, .footprint) [data-book-side="ask"] .book-bar { border-color: var(--negative); }
.dark :is(.order-book, .footprint) [data-book-side="ask"] .book-bar::before { background: var(--negative); }

/* Order book: sizing and text. Bars anchor on the right edge; 2px gap between bars. */
.order-book [data-book-side] > * { position: relative; display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); align-items: center; height: 24px; padding: 0 12px; font-variant-numeric: tabular-nums; }
.order-book .book-price, .order-book .book-size, .order-book .book-total { position: relative; }
.order-book .book-size, .order-book .book-total { text-align: right; }
.order-book .book-bar { top: 1px; bottom: 1px; right: 0; transition: width 300ms; }
.order-book .book-price { color: var(--text-secondary); }
.order-book .book-size { color: var(--text-primary); }
.order-book .book-total { color: var(--text-primary); opacity: 0.45; }
.order-book .book-mid { color: var(--text-positive); }
/* Buy / sell ratio under the book: subtle fills paired with their text tokens. */
.book-ratio-bid { background: var(--positive-subtle); color: var(--text-positive); }
.book-ratio-ask { background: var(--negative-subtle); color: var(--text-negative); }

/* Footprint: sizing and text. Sell bars anchor on the centre line from the left cell, buy bars from
   the right cell; 2px gap between rows and cells. Every number is --text-primary, no opacity. */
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
