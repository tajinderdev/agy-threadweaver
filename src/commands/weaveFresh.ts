import * as vscode from 'vscode';
import * as os from 'os';
import * as path from 'path';
import { ThreadMeta, ThreadStep } from '../models/thread';
import { BrainWatcher } from '../services/brainWatcher';
import { DaemonClient } from '../client/daemonClient';
import { ContextDistiller } from '../services/distiller';

export async function weaveFreshThread(
  thread: ThreadMeta,
  brainWatcher: BrainWatcher,
  daemonClient?: DaemonClient
): Promise<string | undefined> {
  try {
    // 1. Fetch transcript steps from brainWatcher
    const steps = await brainWatcher.loadTranscript(thread.id);

    // 2. If daemon is running, inspect DAG trail to incorporate Context Surgery state (masked/edited nodes)
    let filteredSteps = [...steps];
    if (daemonClient && daemonClient.running) {
      try {
        const trailRes = await daemonClient.getSessionTrail(thread.id);
        if (trailRes && Array.isArray(trailRes.trail)) {
          const trailMap = new Map<string, any>();
          for (const node of trailRes.trail) {
            trailMap.set(node.node_id, node);
          }

          // Filter out masked nodes and apply surgical edits
          filteredSteps = steps.filter((s, idx) => {
            const nodeId = `step_${s.step_index ?? idx}`;
            const node = trailMap.get(nodeId);
            if (node && node.outbound_state === 'MASKED') {
              return false;
            }
            return true;
          }).map((s, idx) => {
            const nodeId = `step_${s.step_index ?? idx}`;
            const node = trailMap.get(nodeId);
            if (node && node.outbound_state === 'EDITED' && Array.isArray(node.content_blocks)) {
              let editedText = '';
              for (const b of node.content_blocks) {
                if (b.type === 'text' && b.text) {
                  editedText += b.text + '\n';
                }
              }
              if (editedText.trim()) {
                return { ...s, content: editedText.trim() };
              }
            }
            return s;
          });
        }
      } catch {
        // Fall back to default raw steps if DAG query fails
      }
    }

    // 3. Generate distilled briefing
    const briefing = ContextDistiller.generateBriefing(thread, filteredSteps);

    // 4. Save briefing to a physical markdown file in the workspace
    let saveUri: vscode.Uri;
    const workspaceFolders = vscode.workspace.workspaceFolders;
    const safeTitle = (thread.title || 'session')
      .replace(/[^a-zA-Z0-9_\-]/g, '_')
      .slice(0, 30);
    const fileName = `context_${safeTitle}_${thread.id.substring(0, 8)}.md`;

    if (workspaceFolders && workspaceFolders.length > 0) {
      saveUri = vscode.Uri.joinPath(workspaceFolders[0].uri, fileName);
    } else {
      saveUri = vscode.Uri.file(path.join(os.tmpdir(), fileName));
    }

    const encoder = new TextEncoder();
    await vscode.workspace.fs.writeFile(saveUri, encoder.encode(briefing));

    // 5. Open newly saved file in editor
    const doc = await vscode.workspace.openTextDocument(saveUri);
    await vscode.window.showTextDocument(doc, { preview: true });

    // 6. Copy starter continuation prompt to clipboard
    const starterPrompt = `Please review @${path.basename(saveUri.fsPath)} to absorb context and verified accomplishments from the prior session. Let's resume seamlessly and proceed with the immediate next tasks.`;
    await vscode.env.clipboard.writeText(starterPrompt);

    vscode.window.showInformationMessage(
      `Context distilled into ${path.basename(saveUri.fsPath)}! Starter prompt copied to clipboard. Paste into your new chat to continue.`,
      'Copy Prompt Again'
    ).then((choice) => {
      if (choice === 'Copy Prompt Again') {
        vscode.env.clipboard.writeText(starterPrompt);
      }
    });

    return saveUri.fsPath;
  } catch (err: any) {
    vscode.window.showErrorMessage(`Failed to weave fresh thread: ${err?.message || err}`);
    return undefined;
  }
}
