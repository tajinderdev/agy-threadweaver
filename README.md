<div align="center">
  <img src="assets/icons/thumb-icon.png" alt="ThreadWeaver Icon" width="128" height="128" />
  <h1>🧵 ThreadWeaver</h1>
  <p><strong>Universal Context Manager (UCM), Thread History, Context Surgery & Zip Backup Extension</strong></p>

  [![Version](https://img.shields.io/visual-studio-marketplace/v/tajinderdev.agy-threadweaver?style=flat-square&label=VS%20Marketplace)](https://marketplace.visualstudio.com/items?itemName=tajinderdev.agy-threadweaver)
  [![Open VSX](https://img.shields.io/open-vsx/v/tajinderdev/agy-threadweaver?style=flat-square&label=Open%20VSX)](https://open-vsx.org/extension/tajinderdev/agy-threadweaver)
  [![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)

</div>

**ThreadWeaver** is an extension for **Google Antigravity IDE** and VS Code environments. Powered by a high-performance Rust daemon (**`ucm-core`**), it provides real-time thread history tracking, context window size monitoring, interactive DAG context surgery, cross-agent handoffs, and portable `.ucm.zip` backups.

---

## 🌟 Key Features

### 1. 🗂️ Sidebar Thread & Context Window Monitor
* **Timeframe & Project Grouping**: Switch between collapsible timeframe sections (*Pinned*, *Today*, *Yesterday*, *Past 7 Days*, *Earlier*, *Older*) and **By Project** workspace grouping using the sidebar toggle or `threadweaver.groupBy`.
* **Real-Time Context Health Badges**:
  * 🟢 **Light** (< 35% threshold)
  * 🟡 **Moderate** (35% – 100% threshold)
  * 🔴 **Heavy / Overloaded** (> threshold)
* **Artifact Explorer**: Browse, inspect, and open all markdown plans, diagrams, and scratch files generated across threads.

### 2. 🦀 Universal Context Manager (`ucm-core` Daemon)
* **Rust Core Engine**: Runs locally on `127.0.0.1:43110` for fast transcript parsing and DAG manipulation.
* **Universal Intermediate Representation (UIR)**: Standardized schema supporting Google Antigravity, Claude Code, Aider, and OpenCodeInterpreter.
* **Real-Time Telemetry Stream**: Server-Sent Events (SSE) push live token counts and turn updates directly to the IDE sidebar.
* **Daemon Lifecycle**: Auto-spawns and manages `ucm-core` with diagnostics and manual start/stop/restart commands.

### 3. ✂️ Interactive Context Surgery & DAG Editor
* **Visual Graph View**: Open via `ThreadWeaver: Context Surgery & DAG Editor` (`threadweaver.openContextSurgery`).
* **Surgical Pruning**: Delete noisy tool outputs, pin crucial decisions, or fork branches to rescue bloated agent threads before reaching context limits.

### 4. 🔀 Loopback Reverse Proxy
* Runs on `127.0.0.1:43111` to intercept agent API requests transparently.
* **Path A**: Live semantic compression and context reduction during active proxying.
* **Path B**: Batch polyfill fallback for non-proxied environments.

### 5. 📦 Portable `.ucm.zip` & Project-Wise Bulk Backups
* **Universal Context Bundle**: Exports complete threads containing:
  * `manifest.json` (UIR metadata, workspace info, overrides & format specs)
  * `transcript.jsonl` (Normalized step sequence)
  * `conversation.md` (Human-readable markdown transcript)
  * `artifacts/` (Attached documents, scratch scripts, diagrams)
* **Project-Wise Bulk Export (`threadweaver.bulkExport`)**: Export selected threads, entire projects, or all threads into a single `.ucm-bundle.zip` (`projects/<project>/*.ucm.zip`) or directly into project subfolders on disk.
* **Bulk Import (`threadweaver.bulkImport`)**: Multi-select `.zip` / `.ucm.zip` / `.ucm-bundle.zip` files or scan a backup folder, filter source projects, remap imported threads to your current workspace or local project folders across machines, and handle duplicates (*Skip*, *Overwrite*, or *Import as Copy*).

### 6. 🚀 Context Distillation ("Weave into Fresh Thread")
* Generate distilled handoff packets with initial goals, milestones, decisions, and modified files.
* Direct clipboard handoff with `conversation://<thread-id>` reference links to launch fresh, focused agent threads.

### 7. 🔌 Local REST Data API & MCP Server
* Integrated MCP tool server (`crates/ucm-mcp`) and local REST API (`127.0.0.1`).
* Allows external AI agents and tools to query transcripts, inspect context DAGs, and monitor token consumption.

---

## 🚀 Installation

### Via Open VSX / VS Code Marketplace
1. Open Extensions view (`Ctrl+Shift+X` / `Cmd+Shift+X`).
2. Search for **ThreadWeaver**.
3. Click **Install**.

### Manual Installation (VSIX)
1. Download latest `agy-threadweaver-<version>.vsix` from [Releases](https://github.com/tajinderdev/agy-threadweaver/releases).
2. Run in terminal:
   ```bash
   antigravity-ide --install-extension agy-threadweaver-0.4.1.vsix
   # or for VS Code:
   code --install-extension agy-threadweaver-0.4.1.vsix
   ```
3. Or in IDE: Extensions > `...` menu > **Install from VSIX...**

---

## ⚙️ Extension Settings

| Setting | Default | Description |
|---|---|---|
| `threadweaver.brainPath` | `""` | Custom path to Antigravity brain directory (defaults to `~/.gemini/antigravity-cli/brain`). |
| `threadweaver.autoSyncOnSuccess` | `true` | Automatically snapshot threads whenever agent completes an action successfully. |
| `threadweaver.contextLimitThreshold` | `2000000` | Token threshold considered high context load. |
| `threadweaver.groupBy` | `"timeframe"` | Group threads by `"timeframe"`, `"project"`, or `"none"`. |
| `threadweaver.groupByTimeframe` | `true` | Legacy setting (use `threadweaver.groupBy`). |
| `threadweaver.ucmDaemonPath` | `""` | Custom binary path for the `ucm-core` executable. |

---

## ⌨️ Useful Commands

| Command | Title |
|---|---|
| `threadweaver.focus` | Focus Threads View (`Ctrl+Alt+Shift+T` / `Cmd+Alt+Shift+T`) |
| `threadweaver.openContextSurgery` | Open Context Surgery & DAG Editor |
| `threadweaver.exportZip` | Export Thread as Zip / `.ucm.zip` |
| `threadweaver.importZip` | Import Thread from Zip |
| `threadweaver.bulkExport` | Bulk Export Threads (Project-Wise) |
| `threadweaver.bulkImport` | Bulk Import Threads (Files / Bundle / Folder) |
| `threadweaver.toggleGroupBy` | Toggle Grouping (By Time / By Project) |
| `threadweaver.assignProject` | Assign / Remap Thread(s) to Project |
| `threadweaver.forkFreshThread` | Weave into Fresh Thread (Distilled Context) |
| `threadweaver.startDaemon` | Start UCM Core Daemon |
| `threadweaver.stopDaemon` | Stop UCM Core Daemon |
| `threadweaver.restartDaemon` | Restart UCM Core Daemon |
| `threadweaver.showDaemonStatus` | Show UCM Daemon Status & Diagnostics |

---

## 🛠️ Development & Contributing

### Prerequisites
* [Node.js](https://nodejs.org/) (v18+)
* [Rust](https://rustup.rs/) (1.75+ for `crates/`)
* Antigravity IDE or VS Code

### Setup & Build
```bash
# Clone repository
git clone https://github.com/tajinderdev/agy-threadweaver.git
cd agy-threadweaver

# Build Rust UCM daemon
cargo build --release --manifest-path crates/Cargo.toml

# Install Node dependencies & compile extension
npm install
npm run compile

# Run tests
npm test

# Package VSIX
npm run package
```

### Publishing
```bash
npx ovsx publish agy-threadweaver-0.4.1.vsix -p <your_token>
```

---

## 📄 License
This project is licensed under the MIT License. See [LICENSE](LICENSE.txt) for details.
