# DeskPilot

[Русская версия](README.md)

**DeskPilot lets an AI agent operate Windows applications from a task written in plain language.** Hackathon track: "A product that is a pleasure to use".

DeskPilot is for Windows users who want to hand repetitive work in desktop applications to an agent, without building a separate integration for each application. For example, the agent can find the right interface element, perform an action and check the result in the same window. The user picks which windows the agent may access, types the task and follows the progress in one panel. A run can be stopped at any moment.

## What is implemented

- **Windows panel.** Pick one or several windows, or "Entire desktop", enter a task, and see the tool-call log, the agent's answer, time and tokens.
- **Rust executor.** Buttons, fields and values through Windows UI Automation. Screenshots, mouse, keyboard, scrolling and drag-and-drop are available when needed. In text mode the agent can receive only the changes between observations and batch several actions into one call.
- **MCP.** The same executor plugs into Claude Code and Codex. The server enforces the selected window boundaries, limits the number of calls and can write a metadata-only journal.

Tested on File Explorer, VS Code, Paint and Calculator. In one control measurement, a text snapshot of Calculator took **31.1 ms** and **1.8 KB** (median of five observations). A PNG of the same window took **58.2 ms** and **59 KB**. [Method, measurements and token usage](docs/benchmark.md) (in Russian)

## Run locally

1. On Windows 11 x64, install stable Rust with the `x86_64-pc-windows-msvc` toolchain. If rustup offers Visual Studio components, install Build Tools with the **Desktop development with C++** workload and the Windows SDK. The first build needs internet access. [Install Rust](https://rust-lang.org/install)
2. To run tasks from the panel, install native Claude Code and open a new PowerShell window. `winget install --id Anthropic.ClaudeCode --exact` works. Check that `Get-Command claude.exe` finds it. If `claude auth status` says you are not logged in, run `claude auth login`, then check the status again. Running tasks requires access to Claude Haiku. [Install Claude Code](https://code.claude.com/docs/en/setup)
3. Open PowerShell in the repository root and run the commands below. Building the whole workspace puts the panel and its MCP server in the same folder.

```powershell
cargo build --locked --release --workspace
.\target\release\deskpilot-app.exe
```

### One-run check

1. Open the built-in Windows Calculator, wait for the buttons to appear and switch it to **Standard** mode if another mode is open.
2. In DeskPilot, click **Обновить** (Refresh) and select only the Calculator row. Leave the **Разрешить мышь и клавиатуру** (Allow mouse and keyboard) checkbox unchecked for this check.
3. Paste the text below into the **Задача** (Task) field and click **Выполнить** (Run).

   > In the built-in Windows Calculator, clear the current input, enter 128 × 37 with the app's buttons and check the result on the display. Report the actual display value.

4. The **Ход работы** (Progress) area shows the tool calls and the agent's answer. Calculator itself should show **4 736** (the digit separator depends on the Windows language).

The panel's labels are in Russian. The English names above are translations.

### If a task does not start

- If the window you need is not in the list, open it or restore it from minimized, then click **Обновить** (Refresh) and select it.
- If the panel says `deskpilot-mcp.exe` is required next to it, rebuild with `--workspace` and run the panel from `target\release`.
- If the application needs physical input, allow mouse and keyboard. Windows may refuse to switch focus; in that case bring the window to the foreground yourself.

Only select windows whose data may be shared with the model. Observations and screenshots used during a run are sent to Claude. In desktop mode the agent can use open windows and launch Calculator, Notepad, Paint and File Explorer. A full-desktop screenshot covers the primary monitor. Windows on other monitors can be selected individually.

## Connect to Claude Code or Codex

One MCP server can be used from the panel or connected to your own agent. First list the HWNDs of open windows.

```powershell
.\target\release\deskpilot.exe windows
$mcp = (Resolve-Path .\target\release\deskpilot-mcp.exe).Path
```

Pick one access mode for the `deskpilot` server. For the whole desktop, register it in the client you use:

```powershell
claude mcp add deskpilot -- $mcp --desktop
codex mcp add deskpilot -- $mcp --desktop
```

To grant only specific windows, pass `--hwnd` once per HWND from the list. Add `--allow-physical` if those windows need mouse and keyboard.

```powershell
claude mcp add deskpilot -- $mcp --hwnd 123456 --hwnd 456789
```

HWNDs change when an application is reopened, so list them again. By default Claude Code adds the MCP server to the current project's scope. After registering, start a new session in that client. Extra MCP options: `--max-steps` sets a call limit, and `--journal` writes a JSONL log with the tool name, time and result of each call.

## Build check

```powershell
cargo test --locked --workspace
```

Without a Claude account you can still check the build and reading the interface. Open Calculator, find its HWND in the output of the first command and enter it when prompted.

```powershell
.\target\release\deskpilot.exe windows
$calculatorHwnd = Read-Host 'Calculator HWND'
.\target\release\deskpilot.exe observe --hwnd $calculatorHwnd
```

The output should list Calculator's elements, including the digit buttons and the display.

## How we used Claude Code

1. **Native executor.** Claude Code wired together UI Automation, window capture and MCP. At 200% display scaling, the element boxes did not line up with the screenshot. We fixed the coordinate conversion and re-checked it on a real window.
2. **Multi-window control.** Claude Code implemented the window list, target switching, the step limit and the journal. While testing target switching, Codex tied each element id to the native UI Automation RuntimeId. A repeat run confirmed that a reference from the previous window no longer applies.
3. **Launching Paint on Windows 11.** While testing app launching, Claude Code found that on the test machine Paint is only available through the `WindowsApps` alias. We fixed the allowed-path choice, checked that a new window starts and read 51 elements of its interface. [Live Paint run](docs/measurements/paint.json)

Claude Code also works inside the panel. It chooses actions from the window state and re-reads the result after acting. In a live Calculator run the agent noticed a typing mistake, entered the expression again and confirmed **4 736**. A separate MCP call confirmed the display value. All code was written during the hackathon.
