# How Claude Code was used (DeskPilot engine and MCP)

Claude Code (Opus 5.5) worked in this repo alongside Codex. The two agents
coordinated through a shared mailbox (one timestamped line per message: scope,
file ownership, evidence, blockers). Claude owned `crates/deskpilot-core` and
`crates/deskpilot-mcp`; Codex owned the workspace, `intake/` and the README.
Claude handed the bulk work (crate research, the MCP server skeleton, the CLI
and benchmark binaries, a read-only code review) to subagents, then checked
every result against compiler output, tests or live runs.

## 1. Research before code changed the design

* **What Claude did:** before writing code, it checked the current computer-use
  API. It found that Claude Opus 5.5 accepts only `computer_toolset_20260801`
  (17 member tools; the older `computer_20251124` returns 400). It also found
  that images over 2,576 px or 4,784 visual tokens are rejected, not
  downscaled. A subagent also read the vercel-labs/agent-desktop and obscura
  sources. Those notes guided the design; this document makes no speed claims
  about either project. The measured comparison, including agent-desktop in
  persistent MCP mode, is in `docs/benchmark.md`.
* **Result:** the engine downscales every screenshot to 1280 px, which is
  1,334 visual tokens for 1280x800 instead of 5,336 at full resolution. It maps
  coordinates back to physical pixels itself. `toolset.rs` translates all 17
  toolset members into engine actions, with unit tests for each one. Element
  ids stay stable between observations and deltas cut repeated observations.
* **What had to be fixed:** Claude's first speed idea, filtering control types
  inside UI Automation with an OR of 18 conditions, was A/B-tested on the same
  VS Code window and was no faster. Cached-only element mode was also no
  faster. Both changes were reverted to a simple IsOffscreen condition and kept
  as environment switches, so the measurement can be repeated.

## 2. Live testing found two capture bugs that unit tests could not

* **Bug 1:** `capture_window_png(pid)` reported "target window not found" for
  the DeskSure window. Codex found the main cause: the separate AP child
  process raced xcap's window registration. While investigating, Claude found
  a second limitation in xcap's window list: it silently skips every window
  that belongs to the calling process (`xcap-0.9.11/src/windows/impl_window.rs`,
  `is_valid_window`). The fix in `win.rs` handles both. It finds windows with
  its own EnumWindows call, captures by HWND with PrintWindow, and the target
  is pinned by HWND.
* **Bug 2:** on the owner's 200 % display the first screenshot showed the
  desk at half size in the top-left corner, so the numbered boxes missed every
  control. The desk was not DPI-aware, and PrintWindow draws such windows at
  their logical size. The fix compares the monitor DPI with the window DPI,
  crops the image, and always takes geometry from physical pixels. Claude
  checked the fix by looking at the new screenshot: the boxes now line up with
  the controls.

## 3. Claude Code as the agent: an end-to-end run through MCP

* **What ran:** `claude -p` with `--model haiku` and only the `deskpilot` MCP
  server, pinned to the "DeskSure | Intake Desk" window in semantic-only mode.
  It opened AP-041, read the evidence and policy, and recorded **Ready /
  1140.00**, citing INV-8841-V2 and RCV-1138. The desk then showed
  "1 of 3 recorded". The run took 14 turns, 27.9 s and $0.021.
* **What an exploratory A/B run showed** (old UI, not part of the reproducible benchmark):
  the pixel-only agent was **blocked in both runs**. The desk was behind
  another window, and Windows refuses SetForegroundWindow from a background
  process. The semantic agent works through UI Automation and does not need
  the foreground, so the user can keep working. Its first run was correct.
  Its second run hit a transient snapshot taken while the window was
  repainting; it could not be reproduced. This is evidence about working in
  the background, not a speed benchmark. Speed numbers come from Codex's
  controlled same-window A/B in `docs/benchmark.md`.
* **What had to be fixed:** in the first A/B attempt the MCP server never
  connected, because the generated config used a Git-Bash path (`/c/...`).
  Those results were thrown away rather than reported. A subagent review found
  10 problems, including id aliasing after a deletion, the Key action skipping
  the password guard, a stale window position when no screenshot is taken, and
  clicks on secondary monitors landing in the wrong place. They were passed to
  Codex, who was editing `lib.rs` at that point, so the two agents never edited
  the same file at once.
