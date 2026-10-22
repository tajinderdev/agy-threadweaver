import * as fs from 'fs';
import * as path from 'path';
import * as vscode from 'vscode';
import AdmZip from 'adm-zip';
import { ThreadMeta, ThreadStep } from '../models/thread';
import { BrainWatcher } from '../services/brainWatcher';
import { DaemonClient } from '../client/daemonClient';
import { ZipService } from '../services/zipService';

export interface UcmManifest {
  format: 'ucm-package';
  schema_version: '1.0.0';
  ucm_version: string;
  session_id: string;
  title: string;
  agent_backend: string;
  created_at: string;
  exported_at: string;
  metrics: any;
}

export async function exportUcmZip(
  thread: ThreadMeta,
  brainWatcher: BrainWatcher,
  daemonClient?: DaemonClient
): Promise<string | undefined> {
  const threadDir = thread.threadPath || path.join(brainWatcher.getPrimaryBrainDirectory(), thread.id);
  const sanitizedTitle = thread.title
    .replace(/[^a-zA-Z0-9_\-\s]/g, '')
    .trim()
    .slice(0, 40)
    .replace(/\s+/g, '_');

  const defaultFileName = `${sanitizedTitle || 'thread'}_${thread.id.slice(0, 8)}.ucm.zip`;

  const saveUri = await vscode.window.showSaveDialog({
    defaultUri: vscode.Uri.file(defaultFileName),
    filters: {
      'Universal Context Manager Archive': ['zip'],
    },
    title: 'Export Universal Context Archive (.ucm.zip)',
  });

  if (!saveUri) {
    return undefined;
  }

  const zip = new AdmZip();

  // 1. Add ucm manifest.json
  const manifest: UcmManifest = {
    format: 'ucm-package',
    schema_version: '1.0.0',
    ucm_version: '0.1.0',
    session_id: thread.id,
    title: thread.title,
    agent_backend: thread.workspace?.name || 'antigravity',
    created_at: thread.createdAt,
    exported_at: new Date().toISOString(),
    metrics: thread.metrics,
  };

  zip.addFile(
    'manifest.json',
    Buffer.from(JSON.stringify(manifest, null, 2), 'utf-8'),
    'UCM Standard Package Manifest'
  );

  // 2. Add thread_meta.json for 100% backward compatibility
  zip.addFile(
    'thread_meta.json',
    Buffer.from(JSON.stringify(thread, null, 2), 'utf-8'),
    'Legacy ThreadWeaver Metadata'
  );

  // 3. Load transcript & add human-readable conversation.md
  const transcript: ThreadStep[] = await brainWatcher.loadTranscript(thread.id);
  const markdownContent = generateReadableMarkdown(thread, transcript);
  zip.addFile(
    'conversation.md',
    Buffer.from(markdownContent, 'utf-8'),
    'Human-readable conversation transcript'
  );

  // 4. Add raw transcript logs if present
  const transcriptPath = path.join(threadDir, '.system_generated', 'logs', 'transcript.jsonl');
  if (fs.existsSync(transcriptPath)) {
    zip.addLocalFile(transcriptPath, 'logs');
  }

  const fullTranscriptPath = path.join(threadDir, '.system_generated', 'logs', 'transcript_full.jsonl');
  if (fs.existsSync(fullTranscriptPath)) {
    zip.addLocalFile(fullTranscriptPath, 'logs');
  }

  // 5. Add all artifacts & scratch files
  for (const artifact of thread.artifacts) {
    if (fs.existsSync(artifact.absolutePath)) {
      const zipSubFolder = artifact.isScratch ? 'artifacts/scratch' : 'artifacts';
      zip.addLocalFile(artifact.absolutePath, zipSubFolder);
    }
  }

  // 6. If daemon is running, bundle normalized UIR DAG graph
  if (daemonClient && daemonClient.running) {
    try {
      const dagRes = await daemonClient.getSessionNodes(thread.id);
      if (dagRes && Array.isArray(dagRes.nodes)) {
        zip.addFile(
          'uir_graph.json',
          Buffer.from(JSON.stringify(dagRes.nodes, null, 2), 'utf-8'),
          'Normalized UIR DAG Nodes'
        );
      }
    } catch {
      // Ignore daemon query failures during export
    }
  }

  await zip.writeZipPromise(saveUri.fsPath);
  return saveUri.fsPath;
}

export async function importUcmZip(
  brainWatcher: BrainWatcher,
  daemonClient?: DaemonClient
): Promise<string | undefined> {
  const fileUris = await vscode.window.showOpenDialog({
    canSelectFiles: true,
    canSelectFolders: false,
    canSelectMany: false,
    filters: {
      'UCM / Thread Archives': ['zip'],
    },
    title: 'Select Universal Context Archive (.ucm.zip) to Import',
  });

  if (!fileUris || fileUris.length === 0) {
    return undefined;
  }

  const zipPath = fileUris[0].fsPath;
  const zip = new AdmZip(zipPath);
  const zipEntries = zip.getEntries();

  // Inspect manifest.json or thread_meta.json
  const manifestEntry = zipEntries.find((e) => e.entryName === 'manifest.json');
  const metaEntry = zipEntries.find((e) => e.entryName === 'thread_meta.json');

  let threadId = `imported_${Date.now()}`;
  let title = 'Imported Thread';

  if (manifestEntry) {
    try {
      const manifest: UcmManifest = JSON.parse(manifestEntry.getData().toString('utf8'));
      if (manifest.session_id) {
        threadId = manifest.session_id;
      }
      if (manifest.title) {
        title = manifest.title;
      }
    } catch {
      // Fallback
    }
  } else if (metaEntry) {
    try {
      const meta = JSON.parse(metaEntry.getData().toString('utf8'));
      if (meta.id) {
        threadId = meta.id;
      }
      if (meta.title) {
        title = meta.title;
      }
    } catch {
      // Fallback
    }
  }

  const targetBrainDir = brainWatcher.getPrimaryBrainDirectory();
  const destThreadDir = path.join(targetBrainDir, threadId);
  const logsDir = path.join(destThreadDir, '.system_generated', 'logs');

  if (!fs.existsSync(logsDir)) {
    fs.mkdirSync(logsDir, { recursive: true });
  }

  // Extract entries to target structure
  for (const entry of zipEntries) {
    if (entry.isDirectory) {
      continue;
    }

    const entryName = entry.entryName.replace(/\\/g, '/');

    if (entryName.startsWith('logs/')) {
      const fileName = path.basename(entryName);
      fs.writeFileSync(path.join(logsDir, fileName), entry.getData());
    } else if (entryName.startsWith('artifacts/scratch/')) {
      const scratchDir = path.join(destThreadDir, 'scratch');
      if (!fs.existsSync(scratchDir)) {
        fs.mkdirSync(scratchDir, { recursive: true });
      }
      fs.writeFileSync(path.join(scratchDir, path.basename(entryName)), entry.getData());
    } else if (entryName.startsWith('artifacts/')) {
      fs.writeFileSync(path.join(destThreadDir, path.basename(entryName)), entry.getData());
    } else if (entryName === 'thread_meta.json' || entryName === 'conversation.md' || entryName === 'manifest.json') {
      fs.writeFileSync(path.join(destThreadDir, entryName), entry.getData());
    }
  }

  // Restore into live UCM daemon if uir_graph.json is included
  const graphEntry = zipEntries.find((e) => e.entryName === 'uir_graph.json');
  if (graphEntry && daemonClient && daemonClient.running) {
    try {
      const nodes = JSON.parse(graphEntry.getData().toString('utf8'));
      if (Array.isArray(nodes) && nodes.length > 0) {
        await daemonClient.httpPost(`/v1/sessions/${encodeURIComponent(threadId)}/nodes`, nodes);
      }
    } catch {
      // Continue even if graph sync is skipped
    }
  }

  await brainWatcher.refresh();
  return threadId;
}

function generateReadableMarkdown(thread: ThreadMeta, steps: ThreadStep[]): string {
  const lines: string[] = [];
  lines.push(`# Conversation: ${thread.title}`);
  lines.push(`- **Thread ID**: \`${thread.id}\``);
  lines.push(`- **Created**: ${thread.createdAt}`);
  lines.push(`- **Total Context**: ~${thread.metrics.tokenFormatted} tokens (${thread.metrics.byteSizeFormatted})`);
  lines.push(`- **Total Steps**: ${thread.metrics.stepCount}`);
  lines.push(`- **Artifacts Attached**: ${thread.artifacts.length}`);
  lines.push(`\n---\n`);

  for (const step of steps) {
    const time = step.created_at ? new Date(step.created_at).toLocaleTimeString() : '';

    if (step.type === 'USER_INPUT') {
      lines.push(`### 👤 User (${time})`);
      const cleanContent = (step.content || '')
        .replace(/<USER_REQUEST>([\s\S]*?)<\/USER_REQUEST>/gi, '$1')
        .trim();
      lines.push(cleanContent || '*(empty message)*');
      lines.push('');
    } else {
      lines.push(`### 🤖 Assistant (${time})`);
      if (step.thinking) {
        lines.push('<details><summary>Thought Process</summary>\n');
        lines.push(step.thinking.trim());
        lines.push('\n</details>\n');
      }
      lines.push(step.content || '*(action executed)*');
      lines.push('');
    }
  }

  return lines.join('\n');
}
