//! Layered, top-most, click-through, never-focused window. **Owner: Agent C.**
//!
//! `WS_POPUP` with `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE |
//! WS_EX_TOOLWINDOW`; show with `SW_SHOWNOACTIVATE`; per-monitor-v2 DPI aware. The game must
//! never lose focus (verify with `GetForegroundWindow` before/after).
