---
name: "VRS DirectForce"
description: "Dark motorsport hardware configurator design system with rounded left-rail navigation, high-contrast crimson highlight actions, and tabular telemetry typography."
---

## Overview

VRS DirectForce is a precision desktop hardware configurator for sim-racing drivers tuning direct-drive wheelbase profiles and steering wheel button bindings. The interface evokes a dark carbon pit-wall telemetry console: deep obsidian-slate surfaces eliminate glare during long sessions, while vivid racing crimson highlights mark the active profile, primary save/apply actions, and live button-bind states. Left-hand navigation uses generous rounded pill geometry for effortless visual scanning, paired with crisp geometric and neo-grotesque typography and monospaced tabular readouts for torque, degrees of rotation, and hardware inputs.

## Colors

The palette pairs cool carbon-slate neutrals with a high-visibility racing crimson primary (`#E11D48` container / `#FFB3B6` dark-mode accent) and a telemetry teal tertiary (`#74D8BD`) reserved strictly for connected hardware and active signal states.

- **Primary & Highlight Actions:** Racing crimson (`primary-container` `#E11D48` with `#FFFAF9` text) powers the standout highlight buttons in the left menu and primary profile actions.
- **Surfaces:** Step outward from `surface-container-lowest` (`#0B0E15`) and `surface` (`#10131A`) to `surface-container-low` (`#191C23`) for the rounded left sidebar and `surface-container` (`#1D2027`) for configuration cards.
- **Telemetry Status:** `tertiary` (`#74D8BD`) indicates an online wheelbase or confirmed button binding; `error` (`#FFB4AB`) flags conflicts or disconnected hardware.

```yaml
colors:
  accent: "#E11D48"
  success: "#22C55E"
  warning: "#F59E0B"
  light:
    primary: "#B80035"
    on-primary: "#FFFFFF"
    primary-container: "#E11D48"
    on-primary-container: "#FFFAF9"
    secondary: "#A83544"
    on-secondary: "#FFFFFF"
    secondary-container: "#FD7681"
    on-secondary-container: "#710920"
    tertiary: "#006855"
    on-tertiary: "#FFFFFF"
    tertiary-container: "#00836C"
    on-tertiary-container: "#EEFFF7"
    error: "#BA1A1A"
    on-error: "#FFFFFF"
    error-container: "#FFDAD6"
    on-error-container: "#93000A"
    background: "#F9F9FF"
    on-background: "#191C23"
    surface: "#F9F9FF"
    surface-dim: "#D8D9E4"
    surface-bright: "#F9F9FF"
    surface-container-lowest: "#FFFFFF"
    surface-container-low: "#F2F3FD"
    surface-container: "#ECEDF8"
    surface-container-high: "#E6E8F2"
    surface-container-highest: "#E0E2EC"
    on-surface: "#191C23"
    surface-variant: "#FFDADA"
    on-surface-variant: "#5C3F40"
    outline: "#906F70"
    outline-variant: "#E5BDBE"
    inverse-surface: "#2D3038"
    inverse-on-surface: "#EFF0FA"
    inverse-primary: "#FFB3B6"
    shadow: "#000000"
    scrim: "#000000"
  dark:
    primary: "#FFB3B6"
    on-primary: "#68001A"
    primary-container: "#E11D48"
    on-primary-container: "#FFFAF9"
    secondary: "#FFB3B6"
    on-secondary: "#67001A"
    secondary-container: "#8B1F30"
    on-secondary-container: "#FF9DA3"
    tertiary: "#74D8BD"
    on-tertiary: "#00382D"
    tertiary-container: "#00836C"
    on-tertiary-container: "#EEFFF7"
    error: "#FFB4AB"
    on-error: "#690005"
    error-container: "#93000A"
    on-error-container: "#FFDAD6"
    background: "#10131A"
    on-background: "#E0E2EC"
    surface: "#10131A"
    surface-dim: "#10131A"
    surface-bright: "#363941"
    surface-container-lowest: "#0B0E15"
    surface-container-low: "#191C23"
    surface-container: "#1D2027"
    surface-container-high: "#272A31"
    surface-container-highest: "#32353C"
    on-surface: "#E0E2EC"
    surface-variant: "#5C3F40"
    on-surface-variant: "#E5BDBE"
    outline: "#AC8889"
    outline-variant: "#5C3F40"
    inverse-surface: "#E0E2EC"
    inverse-on-surface: "#2D3038"
    inverse-primary: "#BE0037"
    shadow: "#000000"
    scrim: "#000000"
```

## Typography

**Afacad Flux** drives display and section headings with sharp geometric authority. **Instrument Sans** handles all interface labels, descriptions, and navigation items for effortless legibility in dark mode. **Source Code Pro** renders live hardware metrics, torque limits, rotation angles, and steering wheel button IDs with `tabular-nums` alignment.

```yaml
typography:
  display-lg:
    fontFamily: "Afacad Flux"
    fontSize: 40px
    fontWeight: 700
    lineHeight: 44px
    letterSpacing: -0.5px
  display-lg-mobile:
    fontFamily: "Afacad Flux"
    fontSize: 28px
    fontWeight: 700
    lineHeight: 34px
    letterSpacing: -0.25px
  headline-lg:
    fontFamily: "Afacad Flux"
    fontSize: 28px
    fontWeight: 600
    lineHeight: 34px
    letterSpacing: -0.25px
  headline-md:
    fontFamily: "Afacad Flux"
    fontSize: 22px
    fontWeight: 600
    lineHeight: 28px
    letterSpacing: 0px
  title-lg:
    fontFamily: "Instrument Sans"
    fontSize: 18px
    fontWeight: 600
    lineHeight: 24px
    letterSpacing: 0px
  title-md:
    fontFamily: "Instrument Sans"
    fontSize: 15px
    fontWeight: 600
    lineHeight: 20px
    letterSpacing: 0px
  body-md:
    fontFamily: "Instrument Sans"
    fontSize: 14px
    fontWeight: 400
    lineHeight: 20px
    letterSpacing: 0px
  body-sm:
    fontFamily: "Instrument Sans"
    fontSize: 12px
    fontWeight: 400
    lineHeight: 16px
    letterSpacing: 0.1px
  label-lg:
    fontFamily: "Instrument Sans"
    fontSize: 14px
    fontWeight: 600
    lineHeight: 20px
    letterSpacing: 0.1px
  label-sm:
    fontFamily: "Instrument Sans"
    fontSize: 11px
    fontWeight: 600
    lineHeight: 16px
    letterSpacing: 0.4px
  mono-lg:
    fontFamily: "Source Code Pro"
    fontSize: 20px
    fontWeight: 600
    lineHeight: 24px
    letterSpacing: 0px
  mono-sm:
    fontFamily: "Source Code Pro"
    fontSize: 12px
    fontWeight: 500
    lineHeight: 16px
    letterSpacing: 0.2px
```

## Layout & Spacing

Desktop-first fluid application shell built on a persistent `272px` rounded left navigation rail (`surface-container-low`) and a 12-column fluid main workspace with `24px` page margins and `16px`–`24px` grid gutters. A strict `4px` base step (`8px` primary rhythm) keeps slider tracks, profile cards, and button-binding rows aligned. On smaller viewports (`< 1024px`), the left rail collapses behind a menu toggle and multi-column parameter grids stack into a single column.

```yaml
spacing:
  gutter-xs: 4px
  gutter-sm: 8px
  gutter-md: 16px
  gutter-lg: 24px
  gutter-xl: 32px
  section: 40px
  page-margin: 24px
```

## Elevation & Depth

Depth is communicated through **tonal surface layering** rather than heavy drop shadows. The outer viewport sits on `surface` (`#10131A`), the floating rounded left menu sits on `surface-container-low` (`#191C23`), configuration panels sit on `surface-container` (`#1D2027`), and interactive controls/sliders step up to `surface-container-high` (`#272A31`) with subtle `1px` `outline-variant` hairlines only where needed for control boundaries.

## Shapes

The system pairs a **generously rounded left menu** with crisp, tactile hardware controls. The left sidebar container uses `xl` (`24px`) outer corners with `full` (`9999px`) pill-shaped navigation items and a `full` pill highlight button so the active destination and primary CTA feel unmistakable. Configuration cards use `lg` (`16px`) corners, while inner sliders, inputs, and keybind badges step down to `md` (`12px`) or `sm` (`6px`).

```yaml
rounded:
  sm: 6px
  DEFAULT: 10px
  md: 12px
  lg: 16px
  xl: 24px
  full: 9999px
```

## Motion & Micro-interaction

Motion is crisp and mechanical, tuned to hardware responsiveness. Interactive state changes (hovering a rounded menu item, toggling a profile, or arming a button listener) complete in `100ms`. Panel transitions and modal overlays decelerate cleanly over `200ms`. Only `transform`, `opacity`, and color properties animate, respecting `prefers-reduced-motion`.

```yaml
motion:
  state-change:
    duration: 100ms
    delay: 0ms
    timingFunction: ease-out
  surface-enter:
    duration: 200ms
    delay: 0ms
    timingFunction: cubic-bezier(0.2, 0, 0, 1)
  surface-exit:
    duration: 140ms
    delay: 0ms
    timingFunction: cubic-bezier(0.3, 0, 1, 1)
```

## Voice & Content Strategy

- **Tone of voice:** Direct, technical, and motorsport-authentic ("Active Profile", "Bind Wheel Button", "Max Torque: 16.0 Nm"). Never use marketing fluff or vague confirmation copy.
- **Capitalisation:** Title Case for profile names and navigation items; Sentence case for parameter descriptions and helper hints.
- **Button & action labels:** Verb-led and specific (`Apply to Wheelbase`, `Bind Switch Button`, `New Profile`, `Listen for Input`).
- **Numbers & units:** Always show explicit units (`20.0 Nm`, `540 deg`, `15%`, `BTN 14`) with `tabular-nums` so values never jitter when adjusting sliders.

## Components

Component implementations live as individual HTML sticker sheet files in
`components/`. Each file contains the canonical, styled HTML components with
`<!-- COMPONENT: name -->` comment markers. Read each file before use.

- **Badge** → `@components/badge.html` — `badge-numeric`, `badge-dot`
- **Button** → `@components/button.html` — `button-primary`, `button-icon`, `button-with-icon`
- **Card** → `@components/card.html` — `card-elevated`, `card-action`, `card-interactive`, `card-interactive-2`
- **Slider** → `@components/slider.html` — `slider-continuous`, `slider-discrete`, `slider-range`
