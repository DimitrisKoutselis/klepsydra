---
name: Klepsydra
description: Self-hosted LLM observability where a trace reads like source code.
colors:
  ground: "#0d1117"
  panel: "#151a22"
  elev: "#1b212b"
  hover: "#20262f"
  seam: "#262c36"
  seam-2: "#333a45"
  seam-hover: "#4a525e"
  text: "#e6edf3"
  soft: "#c9d1d9"
  muted: "#8b949e"
  blue: "#79c0ff"
  string-blue: "#a5d6ff"
  purple: "#d2a8ff"
  green: "#56d364"
  amber: "#e3b341"
  red: "#ff7b72"
  primary: "#1f6feb"
  primary-2: "#388bfd"
  primary-hover: "#2a7af0"
typography:
  headline:
    fontFamily: "\"Segoe UI Variable Text\", \"Segoe UI\", -apple-system, BlinkMacSystemFont, system-ui, sans-serif"
    fontSize: "21px"
    fontWeight: 600
    lineHeight: 1.25
    letterSpacing: "-0.01em"
  title:
    fontFamily: "\"Segoe UI Variable Text\", \"Segoe UI\", -apple-system, BlinkMacSystemFont, system-ui, sans-serif"
    fontSize: "15px"
    fontWeight: 600
    lineHeight: 1.5
  body:
    fontFamily: "\"Segoe UI Variable Text\", \"Segoe UI\", -apple-system, BlinkMacSystemFont, system-ui, sans-serif"
    fontSize: "14px"
    fontWeight: 400
    lineHeight: 1.5
  body-dense:
    fontFamily: "\"Segoe UI Variable Text\", \"Segoe UI\", -apple-system, BlinkMacSystemFont, system-ui, sans-serif"
    fontSize: "13px"
    fontWeight: 400
    lineHeight: 1.5
  label:
    fontFamily: "\"Segoe UI Variable Text\", \"Segoe UI\", -apple-system, BlinkMacSystemFont, system-ui, sans-serif"
    fontSize: "11px"
    fontWeight: 600
    letterSpacing: "0.08em"
  mono:
    fontFamily: "ui-monospace, \"Cascadia Mono\", \"SF Mono\", Menlo, Consolas, monospace"
    fontSize: "12.5px"
    fontWeight: 400
    fontFeature: "\"tnum\""
  tag:
    fontFamily: "ui-monospace, \"Cascadia Mono\", \"SF Mono\", Menlo, Consolas, monospace"
    fontSize: "11px"
    fontWeight: 500
    lineHeight: "18px"
rounded:
  bar: "2px"
  sm: "4px"
  md: "6px"
  lg: "8px"
spacing:
  xs: "6px"
  sm: "8px"
  md: "12px"
  panel: "14px"
  gap: "16px"
  page-y: "22px"
  page-x: "28px"
components:
  button:
    backgroundColor: "{colors.elev}"
    textColor: "{colors.text}"
    typography: "{typography.body-dense}"
    rounded: "{rounded.md}"
    padding: "0 12px"
    height: "32px"
  button-hover:
    backgroundColor: "{colors.hover}"
  button-primary:
    backgroundColor: "{colors.primary}"
    textColor: "#ffffff"
    rounded: "{rounded.md}"
    padding: "0 12px"
    height: "32px"
  button-primary-hover:
    backgroundColor: "{colors.primary-hover}"
  button-ghost:
    backgroundColor: "transparent"
    textColor: "{colors.soft}"
    rounded: "{rounded.md}"
  button-danger:
    backgroundColor: "transparent"
    textColor: "{colors.red}"
    rounded: "{rounded.md}"
    padding: "0 12px"
    height: "32px"
  button-sm:
    padding: "0 9px"
    height: "26px"
  input:
    backgroundColor: "{colors.ground}"
    textColor: "{colors.text}"
    typography: "{typography.body-dense}"
    rounded: "{rounded.md}"
    padding: "0 10px"
    height: "32px"
  panel:
    backgroundColor: "{colors.panel}"
    rounded: "{rounded.lg}"
  panel-body:
    padding: "{spacing.panel}"
  tag:
    typography: "{typography.tag}"
    rounded: "{rounded.sm}"
    padding: "0 6px"
  nav-item:
    textColor: "{colors.soft}"
    rounded: "{rounded.md}"
    padding: "7px 10px"
  nav-item-active:
    backgroundColor: "{colors.elev}"
    textColor: "{colors.text}"
  span-row:
    typography: "{typography.body-dense}"
    height: "30px"
    padding: "0 14px"
  timing-bar:
    rounded: "{rounded.bar}"
    height: "8px"
---

# Design System: Klepsydra

<!-- Provenance: direction "Dark-first Console" (digital-design-canon-dark-first-developer-console), code-led, mode Operate, concept seed f58d7c22. Recorded from the shipped server/ui/index.html after finish review (disposition: ship). Reviewed: trace detail desktop and mobile, traces list, sign-in variants (password, OTP, Azure, sign-up). Not re-reviewed, so unverified against this record: sessions, prompts, datasets and runs, admin, and the error-trace path. No image generation was used and no rasters ship: icons are an inline SVG sprite, the scales mark is authored SVG, and the Microsoft four-square logo is the official mark on the Azure button. .impeccable/ref/board.webp and hero.webp are critique references, not approved comps. -->

## Overview

**Creative North Star: "The Trace as Source Code"**

Klepsydra is a dark-first developer console that sits beside a dark IDE for hours. Its central claim is that a trace reads like code: the span tree is set as editor lines with indent guides and syntax-coloured kinds, and beside it a timing gutter draws every span as a bar on one shared time scale. It refuses the category default of a card list plus a separate waterfall chart.

The world is graphite and flat. Depth comes from three stepped surface tones and one-pixel seams, never from shadows. Colour is spent only where it carries a job, using a syntax-highlighting vocabulary: blue for chain and focus, purple for generation, green for tool and success, amber for retriever and warning, red for error. Everything else is a neutral grey ramp. The density is high but legible: 13px tables, 30px span rows, and tabular monospace numerals for every id, token count, cost and duration.

It is a console, not a hacker-terminal costume. The body type is a compact system sans; monospace appears only where the content is machine data. It is also not a copy of Langfuse or LangSmith: the editor-line tree and timing gutter are the identity.

**Key Characteristics:**
- Graphite ground, panel and elevated surfaces separated by 1px seams; no ambient shadows.
- Syntax accents with fixed jobs; no decorative colour.
- System sans for UI, monospace only for ids, numbers, kinds and code.
- Small-caps-style uppercase panel headers in muted grey.
- Destructive actions are dashed red outlines, set apart from other actions.
- One signature motion: the timing gutter replays the run once when a trace opens.
- Self-contained: system fonts, inline SVG, no external requests.

## Colors

A graphite neutral ramp carries the whole interface; five syntax accents and one action blue are the only chroma.

### Primary
- **Action Blue** (primary): fill of the single primary action per form or page head (Sign in, Email me a code, create actions). Its brighter sibling **Action Blue Edge** (primary-2) is the primary button border, the input focus border and focus halo, the checkbox accent, and the tint behind the selected span row. **Action Blue Hover** (primary-hover) is the primary button hover fill.

### Secondary (syntax accents, each with a job)
- **Keyword Blue** (blue): chain and agent kinds, the user role in messages, links, the focus outline, the active nav icon, the active tab underline, JSON keys, the brand mark, the caret.
- **String Blue** (string-blue): JSON string values only.
- **Generation Purple** (purple): generation kind and its timing bars, the assistant role, JSON numbers.
- **Tool Green** (green): tool kind, success state (OK dot, success callouts, confirmation messages), the tool role.
- **Retriever Amber** (amber): retriever kind, the system role, prompt template variables, JSON literals, warnings.
- **Error Red** (red): error kind, failed spans (row name and bar), error status, error callouts and toasts, destructive buttons.

### Neutral
- **Graphite Ground** (ground): page background, the rail, inputs, code blocks, message bubbles, secret fields. Inputs sit on ground so they read as recessed inside panels.
- **Panel** (panel): every panel and the facts strip; sticky table headers.
- **Elevated** (elev): default button fill, hovered table and span rows, the active nav item and active prompt version, avatars, toasts.
- **Hover** (hover): default button hover fill.
- **Seam** (seam): every 1px divider and panel border; gutter quarter lines.
- **Seam 2** (seam-2): control borders, indent guides, scrollbar thumb.
- **Seam Hover** (seam-hover): control border on hover.
- **Text** (text): primary text and titles.
- **Soft Text** (soft): secondary content: nav labels, ids, previews, message bodies, durations.
- **Muted** (muted): labels, panel headers, metadata, token counts, empty states.

### Named Rules
**The Syntax Job Rule.** An accent appears only when it encodes a kind, a role, a status or focus. A colour that means nothing is not used; there are no decorative gradients, tints or brand washes.

**The Tinted Chip Rule.** Coloured labels are the accent at 12% over transparent with the accent as text (`color-mix(in srgb, accent 12%, transparent)`); callouts use the accent at about 7% fill with a 40-45% border. Solid accent fills are reserved for timing bars and status dots.

**The Dashed Danger Rule.** Destructive actions are transparent buttons with a dashed red border at 70%; the border goes solid on hover. In rows of actions they sit apart (18px extra left margin).

## Typography

**Display Font:** none; the system has no display face.
**Body Font:** Segoe UI Variable Text (with Segoe UI, -apple-system, BlinkMacSystemFont, system-ui, sans-serif)
**Label/Mono Font:** ui-monospace (with Cascadia Mono, SF Mono, Menlo, Consolas, monospace)

**Character:** A compact OS sans for everything a person reads, paired with the OS monospace for everything a machine wrote. No web fonts: the UI must load air-gapped from one file.

### Hierarchy
- **Headline** (600, 21px, 1.25, -0.01em): page titles. Sign-in uses the same voice at 22px.
- **Title** (600, 15px): inspector span title, empty-state headings, the wordmark (15px, +0.01em).
- **Body** (400, 14px, 1.5): base text. Chat message bodies read at 13.5px / 1.6.
- **Body Dense** (400, 13px): tables, span rows, buttons, inputs, tabs (tabs at 500).
- **Label** (600, 11px, 0.08em, uppercase): panel headers and in-content block labels (Error, Config, Fetch in code). Table headers use the same at 0.06em.
- **Mono** (400, 12.5px, tabular numerals): ids, costs, tokens, durations, code and JSON (code at 1.6 line height). Fact values and metrics sit at 13px mono.
- **Tag** (500, 11px / 18px mono): kind and role chips.

### Named Rules
**The Machine Data Rule.** Monospace marks machine data only: ids, numbers, kinds, model names, code. Prose, labels and controls stay in the sans. Every number column is right-aligned with tabular numerals so values compare by eye.

**The Honest Number Rule.** Missing values show a muted em dash; tokens without a model price show muted italic "unpriced", never a dash that reads like zero.

## Layout

The shell is a two-column grid: a 232px left rail (wordmark, project picker, nav, user and sign-out at the foot) and a scrolling main area. Pages pad 22px top, 28px sides, 48px bottom, capped at 1680px wide. The page head aligns title and crumbs left with actions pushed right.

Trace detail opens with a facts strip (status, session, user, started, duration, spans, tokens, cost) as one bordered row of cells split by seams, then a two-panel split at 3fr / 2fr (about 60/40): the span tree with its timing gutter, and a sticky inspector (16px from top) with a four-cell metrics row and Input / Output / Metadata tabs. Span rows are a fixed four-column grid: name with indent guides and kind chip, tokens in/out (72px), the gutter (at least 120px, 28%), duration (66px). Indent guides step 18px per depth. The gutter shows quarter lines; ticks label 0, half and total. Prompts use a 260px version list beside the detail.

Spacing rhythm: 6 / 8 / 12px gaps inside components, 14px panel padding and table cell inset, 16px between panels and split columns, 18-22px between page sections.

Responsive:
- At 1600px and wider, span rows also show the model name.
- At 1100px and below, splits stack to one column, the inspector stops being sticky and the tree stops scrolling internally.
- At 760px and below, the rail becomes a top bar (picker and user inline, nav as a horizontal scroller), the facts and metrics become two-column grids, and the span tree drops its kind chips and token column: it holds name, gutter and duration only, with the kind kept as the name's colour. Tokens and cost stay in the inspector.

## Elevation & Depth

The system is flat. Depth is tonal: ground, panel, elevated, in that order, each separated by a 1px seam. Selection and current state use an inset 1px seam ring rather than lift. Inputs sit on the ground tone inside panels so they read as recessed.

### Shadow Vocabulary
- **Toast float** (`box-shadow: 0 8px 24px rgba(0, 0, 0, .4)`): the only true shadow, on transient toasts floating over content.
- **Seam ring** (`box-shadow: inset 0 0 0 1px var(--seam)`): the active nav item and active prompt version.
- **Focus halo** (`box-shadow: 0 0 0 3px rgba(56, 139, 253, .25)`): focused inputs and selects.
- **Selected bar ring** (`box-shadow: 0 0 0 1px var(--ground), 0 0 0 2px <kind colour>`): the timing bar of the selected span.

### Named Rules
**The No-Lift Rule.** Panels, cards and buttons never cast shadows. A surface shows it is above another by being one tone lighter and bordered by a seam.

## Shapes

Small, consistent radii on a strict ladder: 2px on timing bars, 4px on tags and the focus outline, 6px on buttons, inputs, nav items, code blocks and messages, 8px on panels, the facts strip, callouts and toasts. Status dots are the only circles. Borders are always 1px; the only 2px line is the active tab underline. Indent guides are 1px vertical rules drawn as a repeating gradient. Icons are 16px line glyphs from an inline SVG sprite at stroke 1.6 with round caps and joins; the scales mark (Klepsydra as judge) is the wordmark glyph, 22px in the rail and 28px on sign-in.

## Components

### Buttons
Quiet, compact, bordered.
- **Shape:** gently rounded (6px), 32px tall, 12px side padding, 13px / 500 label with an optional 16px icon at 7px gap.
- **Default:** elevated fill, Seam 2 border; hover lifts to the Hover fill and Seam Hover border (150ms).
- **Primary:** Action Blue fill with Action Blue Edge border and white text; one per form or page head.
- **Ghost:** transparent, soft text; hover gains the elevated fill and a seam border. Used for sign-out and low-weight row actions.
- **Danger:** see The Dashed Danger Rule.
- **Sizes:** small (26px, 9px padding, 12px), icon-only (26px square), block (full width, 36px) on sign-in.
- **Disabled:** 50% opacity, not-allowed cursor.

### Chips (kind and role tags)
- **Style:** 11px mono on an 18px line, 6px side padding, 4px radius, accent text on a 12% accent tint (The Tinted Chip Rule).
- **Mapping:** chain and agent blue, generation purple, tool green, retriever amber, span soft, error red; message roles system amber, user blue, assistant purple, tool green. The panel head of the span tree carries a legend of the kinds present.

### Cards / Containers (panels)
- **Corner Style:** 8px.
- **Background:** Panel, with a 1px seam border.
- **Shadow Strategy:** none (The No-Lift Rule).
- **Header:** 44px minimum, 10px x 14px padding, seam underline, uppercase muted label at left, controls pushed right.
- **Internal Padding:** 14px.
- **Callouts:** green tint for success (new API key shown once, with a recessed copyable secret field), red tint for errors.

### Inputs / Fields
- **Style:** 32px tall, ground fill, Seam 2 border, 6px radius, 13px text; labels sit above at 12px muted with a 6px gap. Selects draw their caret with two gradient triangles.
- **Hover:** Seam Hover border.
- **Focus:** Action Blue Edge border plus a 3px blue halo at 25%; checkboxes take the same blue as accent.
- **Error / Disabled:** form messages under the panel head in red (error) or green (ok), 13px.

### Navigation
- **Rail:** 232px, ground background, seam right border. Items are 16px icon plus label, 7px x 10px, 6px radius, soft text; hover takes the panel fill and text colour; the current page takes the elevated fill, a seam ring and a blue icon.
- **Tabs:** 13px / 500 muted labels; hover to text; selected is text colour with a 2px blue underline sitting on the seam.
- **Crumbs:** 13px muted with a back chevron above the page title.
- **Mobile:** the rail becomes a wrapping top bar with the nav as a horizontal scroller and the sign-out label hidden.

### Tables
- **Style:** full width, 13px, 8px x 14px cells divided by seams; sticky 11px uppercase muted headers on the panel tone.
- **Rows:** clickable rows hover to the elevated fill; the primary link is text colour at 500 and drops to soft at 400 once visited. Previews are single-line, ellipsised, 12.5px mono soft.

### Span Tree and Timing Gutter (signature)
The identity of the product. Each span is a 30px editor line: indent guides (1px Seam 2 rules every 18px), a kind chip, the name (red when the span errored), right-aligned muted mono tokens in/out, the gutter, and the soft mono duration. Hover takes the elevated fill; selection takes a 14% Action Blue Edge tint and rings the selected bar. Keyboard focus on the tree shows as a 1px blue inset ring on the selected row. Bars are 8px, 2px radius, filled with the kind colour, positioned on the shared trace time scale with a 2px minimum width. When a trace opens, the bars grow from the left in start order over 0.7s on the expo-out ease, delayed by start offset, replaying the run once; under reduced motion they appear at rest.

### Inspector Messages
LLM inputs and outputs read as messages, not JSON: each is a ground-tone box with a seam border and 6px radius, a header carrying the role chip, and a 13.5px / 1.6 soft body, scrolling past 46vh. Tool calls show as a tool chip plus mono name over a code block. A Raw JSON toggle switches to syntax-coloured JSON (keys blue, strings light blue, numbers purple, literals amber).

### Sign-in
A single 380px column centred on the ground: the Klepsydra logo and wordmark, a 22px title with a muted one-line subtitle, one panel holding exactly one method for the deployment (password, emailed code, or Sign in with Microsoft), and a muted 12px foot line. The Azure button is a default block button carrying the official Microsoft four-square mark at 15px.

## Do's and Don'ts

### Do:
- **Do** separate surfaces with the three graphite tones and 1px seams (The No-Lift Rule).
- **Do** give every accent a job from the syntax vocabulary: blue chain and focus, purple generation, green tool and success, amber retriever and warning, red error.
- **Do** set ids, numbers, kinds and code in monospace with tabular numerals, right-aligned in columns.
- **Do** show a muted em dash for missing values and "unpriced" for tokens without a price.
- **Do** render destructive actions as dashed red outline buttons, set apart from their neighbours.
- **Do** keep one primary (Action Blue) button per form or page head.
- **Do** keep focus visible: 2px blue outline at 2px offset, or the blue halo on inputs.
- **Do** honour prefers-reduced-motion: the gutter replay is the only choreographed motion and it is skipped.
- **Do** keep the UI self-contained: system fonts, inline SVG icons from the sprite, no external requests.

### Don't:
- **Don't** add drop shadows to panels, cards or buttons; the toast is the only floating surface.
- **Don't** use an accent decoratively, as a gradient, or as a large solid fill outside timing bars and status dots.
- **Don't** set prose, labels or controls in monospace, or dress the UI as a hacker terminal (green-on-black, scanlines, blinking cursors).
- **Don't** replace the editor-line span tree and timing gutter with a card list plus a separate waterfall chart.
- **Don't** load web fonts, CDN assets or raster icons.
- **Don't** offer more than one sign-in method on a deployment's sign-in page.
