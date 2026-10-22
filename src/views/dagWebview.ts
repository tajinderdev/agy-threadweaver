import * as vscode from 'vscode';
import { ThreadMeta, ThreadStep } from '../models/thread';
import { DaemonClient } from '../client/daemonClient';
import { BrainWatcher } from '../services/brainWatcher';

export interface DagNodeView {
  id: string;
  role: 'user' | 'assistant' | 'tool' | 'system';
  model?: string;
  timestamp: number | string;
  stepIndex: number;
  content: string;
  thinking?: string;
  toolCalls?: Array<{ name: string; input?: any }>;
  outboundState: 'UNMODIFIED' | 'MASKED' | 'EDITED' | 'PRUNED';
  isActiveHead: boolean;
  parentId?: string;
}

export class DagWebviewPanel {
  public static currentPanel: DagWebviewPanel | undefined;
  private readonly _panel: vscode.WebviewPanel;
  private readonly _extensionUri: vscode.Uri;
  private _disposables: vscode.Disposable[] = [];
  private _thread: ThreadMeta;
  private _nodes: DagNodeView[] = [];
  private _telemetry: any = null;

  private constructor(
    panel: vscode.WebviewPanel,
    extensionUri: vscode.Uri,
    thread: ThreadMeta,
    private readonly daemonClient: DaemonClient,
    private readonly brainWatcher: BrainWatcher
  ) {
    this._panel = panel;
    this._extensionUri = extensionUri;
    this._thread = thread;

    this._panel.onDidDispose(() => this.dispose(), null, this._disposables);

    this._panel.webview.onDidReceiveMessage(
      async (message) => {
        switch (message.command) {
          case 'maskNode': {
            try {
              if (this.daemonClient.running) {
                await this.daemonClient.maskNode(message.nodeId, message.masked);
              }
              const node = this._nodes.find((n) => n.id === message.nodeId);
              if (node) {
                node.outboundState = message.masked ? 'MASKED' : 'UNMODIFIED';
              }
              vscode.window.showInformationMessage(
                `Node ${message.nodeId.slice(0, 8)} ${message.masked ? 'masked from outbound context' : 'unmasked'}.`
              );
              this._renderHtml();
            } catch (err: any) {
              vscode.window.showErrorMessage(`Failed to toggle mask: ${err?.message || err}`);
            }
            return;
          }

          case 'editNode': {
            try {
              if (this.daemonClient.running) {
                await this.daemonClient.editNodePrompt(message.nodeId, message.text);
              }
              const node = this._nodes.find((n) => n.id === message.nodeId);
              if (node) {
                node.content = message.text;
                node.outboundState = 'EDITED';
              }
              vscode.window.showInformationMessage(`Node ${message.nodeId.slice(0, 8)} surgically updated.`);
              this._renderHtml();
            } catch (err: any) {
              vscode.window.showErrorMessage(`Failed to edit node: ${err?.message || err}`);
            }
            return;
          }

          case 'rewindHead': {
            try {
              if (this.daemonClient.running) {
                await this.daemonClient.rewindSession(this._thread.id, message.nodeId);
              }
              for (const n of this._nodes) {
                n.isActiveHead = n.id === message.nodeId;
              }
              vscode.window.showInformationMessage(
                `Context active head rewound to node ${message.nodeId.slice(0, 8)}.`
              );
              this._renderHtml();
            } catch (err: any) {
              vscode.window.showErrorMessage(`Failed to rewind head: ${err?.message || err}`);
            }
            return;
          }

          case 'weaveFresh': {
            vscode.commands.executeCommand('threadweaver.forkFreshThread', this._thread);
            return;
          }

          case 'exportZip': {
            vscode.commands.executeCommand('threadweaver.exportZip', this._thread);
            return;
          }

          case 'refresh': {
            await this._loadData();
            this._renderHtml();
            return;
          }
        }
      },
      null,
      this._disposables
    );
  }

  public static async render(
    extensionUri: vscode.Uri,
    thread: ThreadMeta,
    daemonClient: DaemonClient,
    brainWatcher: BrainWatcher
  ) {
    const column = vscode.window.activeTextEditor
      ? vscode.window.activeTextEditor.viewColumn
      : undefined;

    if (DagWebviewPanel.currentPanel) {
      DagWebviewPanel.currentPanel._thread = thread;
      DagWebviewPanel.currentPanel._panel.reveal(column);
      await DagWebviewPanel.currentPanel._loadData();
      DagWebviewPanel.currentPanel._renderHtml();
      return;
    }

    const panel = vscode.window.createWebviewPanel(
      'threadweaverDag',
      `DAG Surgery: ${thread.title}`,
      column || vscode.ViewColumn.One,
      {
        enableScripts: true,
        retainContextWhenHidden: true,
      }
    );

    DagWebviewPanel.currentPanel = new DagWebviewPanel(
      panel,
      extensionUri,
      thread,
      daemonClient,
      brainWatcher
    );

    await DagWebviewPanel.currentPanel._loadData();
    DagWebviewPanel.currentPanel._renderHtml();
  }

  private async _loadData() {
    // 1. Fetch transcript steps from local watcher
    const steps = await this.brainWatcher.loadTranscript(this._thread.id);

    // 2. Attempt to fetch UIR nodes from live daemon if running
    let uirNodes: any[] = [];
    if (this.daemonClient.running) {
      try {
        const res = await this.daemonClient.getSessionNodes(this._thread.id);
        if (res && Array.isArray(res.nodes)) {
          uirNodes = res.nodes;
        }
        const telRes = await this.daemonClient.getTelemetry(this._thread.id);
        if (telRes && telRes.telemetry) {
          this._telemetry = telRes.telemetry;
        }
      } catch {
        // Fall back to local step reconstruction
      }
    }

    // 3. Construct DAG Node views
    if (uirNodes.length > 0) {
      const activeHead = this._thread.id;
      this._nodes = uirNodes.map((un: any, idx: number) => {
        let textContent = '';
        if (Array.isArray(un.content_blocks)) {
          for (const b of un.content_blocks) {
            if (b.type === 'text' && b.text) {
              textContent += b.text + '\n';
            } else if (b.type === 'tool_result' && b.content) {
              textContent += `[Result] ${b.content}\n`;
            }
          }
        }
        return {
          id: un.node_id || `node_${idx}`,
          role: (un.role || 'user').toLowerCase(),
          model: un.model,
          timestamp: un.timestamp || Date.now(),
          stepIndex: idx + 1,
          content: textContent.trim(),
          outboundState: un.outbound_state || 'UNMODIFIED',
          isActiveHead: idx === uirNodes.length - 1,
          parentId: un.parent_node_id,
        };
      });
    } else {
      // Reconstruct DAG nodes from transcript steps
      this._nodes = steps.map((s: ThreadStep, idx: number) => {
        const isUser = s.type === 'USER_INPUT';
        let rawContent = s.content || '';
        if (isUser) {
          rawContent = rawContent.replace(/<USER_REQUEST>([\s\S]*?)<\/USER_REQUEST>/gi, '$1').trim();
        }

        const tools = (s.tool_calls || []).map((tc: any) => ({
          name: tc.tool || tc.name || 'tool',
          input: tc.arguments || tc.args,
        }));

        return {
          id: `step_${s.step_index ?? idx}`,
          role: isUser ? 'user' : 'assistant',
          model: (s as any).model || undefined,
          timestamp: s.created_at || Date.now(),
          stepIndex: s.step_index ?? idx + 1,
          content: rawContent,
          thinking: s.thinking,
          toolCalls: tools,
          outboundState: 'UNMODIFIED',
          isActiveHead: idx === steps.length - 1,
        };
      });
    }
  }

  private _renderHtml() {
    this._panel.title = `DAG Surgery: ${this._thread.title}`;
    this._panel.webview.html = this._getHtmlForWebview();
  }

  private _getHtmlForWebview(): string {
    const t = this._thread;
    const m = t.metrics;

    // Determine load & health badge
    const tokenCount = this._telemetry?.active_window_tokens ?? m.tokenEstimate;
    let healthStatus = 'LIGHT';
    let healthColor = 'var(--vscode-charts-green, #4caf50)';
    if (tokenCount >= 80000) {
      healthStatus = 'HEAVY';
      healthColor = 'var(--vscode-charts-red, #f44336)';
    } else if (tokenCount >= 30000) {
      healthStatus = 'MODERATE';
      healthColor = 'var(--vscode-charts-yellow, #ff9800)';
    }

    const nodesHtml =
      this._nodes.length === 0
        ? '<div class="empty-state">No context nodes available in this session DAG.</div>'
        : this._nodes
            .map((n) => {
              const roleIcon =
                n.role === 'user' ? '👤' : n.role === 'assistant' ? '🤖' : n.role === 'tool' ? '🛠️' : '⚙️';
              const roleClass =
                n.role === 'user'
                  ? 'role-user'
                  : n.role === 'assistant'
                  ? 'role-assistant'
                  : 'role-tool';

              const activeHeadBadge = n.isActiveHead
                ? '<span class="badge badge-head">★ ACTIVE HEAD</span>'
                : '';

              const stateBadgeClass =
                n.outboundState === 'MASKED'
                  ? 'badge-masked'
                  : n.outboundState === 'EDITED'
                  ? 'badge-edited'
                  : n.outboundState === 'PRUNED'
                  ? 'badge-pruned'
                  : 'badge-unmodified';

              let toolsSnippet = '';
              if (n.toolCalls && n.toolCalls.length > 0) {
                toolsSnippet = `
                  <div class="tool-list">
                    <span class="tool-label">Tools:</span>
                    ${n.toolCalls
                      .map(
                        (tc) =>
                          `<span class="tool-tag">${this.escapeHtml(tc.name)}</span>`
                      )
                      .join(' ')}
                  </div>
                `;
              }

              let thinkingSnippet = '';
              if (n.thinking) {
                thinkingSnippet = `
                  <details class="thinking-details">
                    <summary>🧠 Model Reasoning Chain</summary>
                    <pre>${this.escapeHtml(n.thinking)}</pre>
                  </details>
                `;
              }

              return `
              <div class="dag-node-card ${n.isActiveHead ? 'active-head-card' : ''}" id="card_${n.id}">
                <div class="node-header">
                  <div class="node-meta">
                    <span class="role-badge ${roleClass}">${roleIcon} ${n.role.toUpperCase()}</span>
                    <span class="step-num">Step #${n.stepIndex}</span>
                    <span class="node-id"><code>${this.escapeHtml(n.id)}</code></span>
                    ${activeHeadBadge}
                    <span class="badge ${stateBadgeClass}">${n.outboundState}</span>
                  </div>
                  <div class="node-actions">
                    <button class="action-btn" title="Toggle Mask: Exclude/Include in Outbound Context" onclick="toggleMask('${n.id}', ${n.outboundState !== 'MASKED'})">
                      ${n.outboundState === 'MASKED' ? '👁️ Unmask' : '🚫 Mask Node'}
                    </button>
                    <button class="action-btn" title="Edit Prompt In-Place" onclick="openEditModal('${n.id}')">
                      ✏️ In-Place Edit
                    </button>
                    <button class="action-btn" title="Rewind Context Head to this Node" onclick="rewindToNode('${n.id}')">
                      ⏪ Rewind Head
                    </button>
                  </div>
                </div>

                ${thinkingSnippet}

                <div class="node-content" id="content_${n.id}">
                  <pre class="content-preview">${this.escapeHtml(n.content || '(empty observation or prompt)')}</pre>
                </div>

                ${toolsSnippet}
              </div>
            `;
            })
            .join('\n');

    return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>Context Surgery DAG: ${this.escapeHtml(t.title)}</title>
  <style>
    :root {
      --bg: var(--vscode-editor-background, #1e1e1e);
      --fg: var(--vscode-editor-foreground, #d4d4d4);
      --card-bg: var(--vscode-sideBar-background, #252526);
      --border: var(--vscode-widget-border, rgba(128, 128, 128, 0.25));
      --accent: var(--vscode-button-background, #007acc);
      --accent-hover: var(--vscode-button-hoverBackground, #0062a3);
      --font: var(--vscode-font-family, -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif);
      --font-mono: var(--vscode-editor-font-family, Consolas, monospace);
    }
    * { box-sizing: border-box; }
    body {
      font-family: var(--font);
      background: var(--bg);
      color: var(--fg);
      margin: 0;
      padding: 24px 32px;
      line-height: 1.5;
    }
    .header-banner {
      background: var(--card-bg);
      border: 1px solid var(--border);
      border-radius: 8px;
      padding: 20px 24px;
      margin-bottom: 24px;
      display: flex;
      flex-direction: column;
      gap: 16px;
    }
    .banner-top {
      display: flex;
      justify-content: space-between;
      align-items: center;
      flex-wrap: wrap;
      gap: 16px;
    }
    .title-area h1 {
      margin: 0 0 6px 0;
      font-size: 22px;
      font-weight: 600;
    }
    .sub-meta {
      font-size: 13px;
      color: var(--vscode-descriptionForeground, #888);
      display: flex;
      gap: 16px;
      flex-wrap: wrap;
    }
    .top-actions {
      display: flex;
      gap: 10px;
    }
    .telemetry-strip {
      display: flex;
      gap: 20px;
      background: rgba(0,0,0,0.2);
      padding: 12px 18px;
      border-radius: 6px;
      border: 1px solid var(--border);
      flex-wrap: wrap;
    }
    .tel-metric {
      display: flex;
      flex-direction: column;
    }
    .tel-metric .label {
      font-size: 11px;
      text-transform: uppercase;
      color: var(--vscode-descriptionForeground, #888);
      letter-spacing: 0.05em;
    }
    .tel-metric .value {
      font-size: 16px;
      font-weight: 600;
      margin-top: 2px;
    }
    .health-badge {
      display: inline-block;
      padding: 3px 10px;
      border-radius: 12px;
      font-size: 12px;
      font-weight: 700;
      color: #fff;
      background-color: ${healthColor};
    }
    .dag-container {
      display: flex;
      flex-direction: column;
      gap: 16px;
    }
    .dag-node-card {
      background: var(--card-bg);
      border: 1px solid var(--border);
      border-radius: 8px;
      padding: 18px 20px;
      transition: all 0.2s ease;
      position: relative;
    }
    .dag-node-card:hover {
      border-color: var(--accent);
      box-shadow: 0 4px 14px rgba(0,0,0,0.25);
    }
    .active-head-card {
      border: 2px solid #00bcd4 !important;
      box-shadow: 0 0 16px rgba(0, 188, 212, 0.25);
    }
    .node-header {
      display: flex;
      justify-content: space-between;
      align-items: center;
      margin-bottom: 12px;
      flex-wrap: wrap;
      gap: 12px;
    }
    .node-meta {
      display: flex;
      align-items: center;
      gap: 10px;
      flex-wrap: wrap;
    }
    .role-badge {
      font-weight: 600;
      font-size: 12px;
      padding: 3px 8px;
      border-radius: 4px;
    }
    .role-user { background: rgba(0, 122, 204, 0.2); color: #4fc1ff; }
    .role-assistant { background: rgba(76, 175, 80, 0.2); color: #81c784; }
    .role-tool { background: rgba(255, 152, 0, 0.2); color: #ffb74d; }
    .step-num { font-size: 12px; color: var(--vscode-descriptionForeground, #888); }
    .node-id code { font-family: var(--font-mono); font-size: 11px; }
    .badge {
      font-size: 11px;
      font-weight: 600;
      padding: 2px 8px;
      border-radius: 10px;
      text-transform: uppercase;
    }
    .badge-head { background: #00bcd4; color: #000; }
    .badge-unmodified { background: rgba(76, 175, 80, 0.2); color: #4caf50; border: 1px solid #4caf50; }
    .badge-masked { background: rgba(244, 67, 54, 0.2); color: #f44336; border: 1px solid #f44336; }
    .badge-edited { background: rgba(156, 39, 176, 0.2); color: #ba68c8; border: 1px solid #ba68c8; }
    .badge-pruned { background: rgba(33, 150, 243, 0.2); color: #64b5f6; border: 1px solid #64b5f6; }
    .node-actions {
      display: flex;
      gap: 8px;
    }
    button {
      background: var(--vscode-button-secondaryBackground, #3a3d41);
      color: var(--vscode-button-secondaryForeground, #ffffff);
      border: 1px solid var(--border);
      border-radius: 4px;
      padding: 5px 12px;
      cursor: pointer;
      font-size: 12px;
      font-weight: 500;
      transition: background 0.15s;
    }
    button:hover {
      background: var(--vscode-button-secondaryHoverBackground, #45494e);
    }
    .btn-primary {
      background: var(--accent);
      color: var(--vscode-button-foreground, #ffffff);
      border: none;
    }
    .btn-primary:hover {
      background: var(--accent-hover);
    }
    .node-content pre {
      font-family: var(--font-mono);
      font-size: 13px;
      background: rgba(0,0,0,0.25);
      padding: 12px;
      border-radius: 6px;
      overflow-x: auto;
      max-height: 240px;
      white-space: pre-wrap;
      word-break: break-word;
      margin: 8px 0;
    }
    .tool-list {
      margin-top: 8px;
      font-size: 12px;
      display: flex;
      align-items: center;
      gap: 8px;
      flex-wrap: wrap;
    }
    .tool-tag {
      background: rgba(255, 152, 0, 0.15);
      border: 1px solid rgba(255, 152, 0, 0.4);
      color: #ffb74d;
      padding: 2px 6px;
      border-radius: 4px;
      font-family: var(--font-mono);
      font-size: 11px;
    }
    .thinking-details {
      margin: 8px 0;
      background: rgba(147, 51, 234, 0.1);
      border-left: 3px solid #9333ea;
      padding: 8px 12px;
      border-radius: 4px;
      font-size: 12px;
    }
    .thinking-details summary {
      cursor: pointer;
      font-weight: 600;
      color: #c084fc;
    }
    .modal-overlay {
      display: none;
      position: fixed;
      top: 0; left: 0; width: 100vw; height: 100vh;
      background: rgba(0,0,0,0.65);
      justify-content: center;
      align-items: center;
      z-index: 1000;
    }
    .modal-dialog {
      background: var(--card-bg);
      border: 1px solid var(--border);
      border-radius: 8px;
      width: 680px;
      max-width: 90%;
      padding: 24px;
      box-shadow: 0 10px 30px rgba(0,0,0,0.5);
    }
    .modal-dialog h3 {
      margin-top: 0;
      margin-bottom: 12px;
      font-size: 18px;
    }
    .modal-dialog textarea {
      width: 100%;
      height: 200px;
      background: var(--bg);
      color: var(--fg);
      border: 1px solid var(--border);
      border-radius: 6px;
      padding: 10px;
      font-family: var(--font-mono);
      font-size: 13px;
      resize: vertical;
    }
    .modal-actions {
      display: flex;
      justify-content: flex-end;
      gap: 12px;
      margin-top: 16px;
    }
    .empty-state {
      text-align: center;
      padding: 40px;
      color: var(--vscode-descriptionForeground, #888);
      font-style: italic;
    }
  </style>
</head>
<body>
  <div class="header-banner">
    <div class="banner-top">
      <div class="title-area">
        <h1>🧬 Thread Context Surgery & DAG Explorer</h1>
        <div class="sub-meta">
          <span><strong>Session:</strong> ${this.escapeHtml(t.title)}</span>
          <span><strong>ID:</strong> <code>${this.escapeHtml(t.id)}</code></span>
          <span><strong>Nodes:</strong> ${this._nodes.length}</span>
        </div>
      </div>
      <div class="top-actions">
        <button class="btn-primary" onclick="postAction('refresh')">🔄 Refresh DAG</button>
        <button onclick="postAction('weaveFresh')">⚡ Weave Fresh Thread</button>
        <button onclick="postAction('exportZip')">📦 Export .ucm.zip</button>
      </div>
    </div>

    <div class="telemetry-strip">
      <div class="tel-metric">
        <span class="label">Context Health</span>
        <span class="value"><span class="health-badge">${healthStatus}</span></span>
      </div>
      <div class="tel-metric">
        <span class="label">Active Window</span>
        <span class="value">~${tokenCount.toLocaleString()} tokens</span>
      </div>
      <div class="tel-metric">
        <span class="label">Daemon IPC</span>
        <span class="value" style="color: ${this.daemonClient.running ? '#4caf50' : '#888'};">
          ${this.daemonClient.running ? '● Connected (Port ' + this.daemonClient.proxyPort + ')' : '○ Standalone'}
        </span>
      </div>
      <div class="tel-metric">
        <span class="label">Surgery Capabilities</span>
        <span class="value" style="font-size: 12px; font-weight: normal; margin-top: 4px;">
          Active Head Rewind • In-Place Edit • Outbound Masking
        </span>
      </div>
    </div>
  </div>

  <div class="dag-container">
    ${nodesHtml}
  </div>

  <!-- In-Place Edit Modal -->
  <div class="modal-overlay" id="editModal">
    <div class="modal-dialog">
      <h3 id="modalTitle">✏️ Surgical In-Place Prompt Modification</h3>
      <p style="font-size: 12px; color: var(--vscode-descriptionForeground, #888); margin-bottom: 12px;">
        Modifying this node will update the context graph and set its outbound state to <code>EDITED</code>. Subsequent LLM requests will see the revised text.
      </p>
      <input type="hidden" id="editNodeId" value="" />
      <textarea id="editTextarea"></textarea>
      <div class="modal-actions">
        <button onclick="closeEditModal()">Cancel</button>
        <button class="btn-primary" onclick="saveEdit()">Save Surgical Change</button>
      </div>
    </div>
  </div>

  <script>
    const vscode = acquireVsCodeApi();

    function postAction(command, data) {
      vscode.postMessage({ command, ...(data || {}) });
    }

    function toggleMask(nodeId, masked) {
      vscode.postMessage({ command: 'maskNode', nodeId, masked });
    }

    function rewindToNode(nodeId) {
      if (confirm('Rewind active context head to node ' + nodeId + '? All subsequent agent actions will branch from this step.')) {
        vscode.postMessage({ command: 'rewindHead', nodeId });
      }
    }

    function openEditModal(nodeId) {
      document.getElementById('editNodeId').value = nodeId;
      const card = document.getElementById('card_' + nodeId);
      const pre = card.querySelector('.content-preview');
      document.getElementById('editTextarea').value = pre ? pre.textContent : '';
      document.getElementById('modalTitle').textContent = '✏️ Edit Node: ' + nodeId;
      document.getElementById('editModal').style.display = 'flex';
    }

    function closeEditModal() {
      document.getElementById('editModal').style.display = 'none';
    }

    function saveEdit() {
      const nodeId = document.getElementById('editNodeId').value;
      const text = document.getElementById('editTextarea').value;
      vscode.postMessage({ command: 'editNode', nodeId, text });
      closeEditModal();
    }
  </script>
</body>
</html>`;
  }

  private escapeHtml(str: string): string {
    return (str || '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  public dispose() {
    DagWebviewPanel.currentPanel = undefined;
    this._panel.dispose();
    while (this._disposables.length) {
      const d = this._disposables.pop();
      if (d) {
        d.dispose();
      }
    }
  }
}
