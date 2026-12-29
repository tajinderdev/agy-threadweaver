import * as fs from 'fs';
import * as path from 'path';
import * as vscode from 'vscode';
import AdmZip from 'adm-zip';
import { ThreadMeta, ThreadStep, WorkspaceDetails } from '../models/thread';
import { BrainWatcher } from '../services/brainWatcher';
import { DaemonClient } from '../client/daemonClient';
import { StorageService, StoredThreadOverride } from '../services/storageService';

export interface UcmManifest {
  format: 'ucm-package';
  schema_version: '1.0.0';
  ucm_version: string;
  session_id: string;
  title: string;
  agent_backend: string;
  workspace?: WorkspaceDetails;
  overrides?: StoredThreadOverride;
  created_at: string;
  exported_at: string;
  metrics: any;
}

export interface UcmBundleThreadRef {
  session_id: string;
  title: string;
  archive_path: string;
}

export interface UcmBundleProjectEntry {
  slug: string;
  name: string;
  path?: string;
  uri?: string;
  corpus?: string;
  threads: UcmBundleThreadRef[];
}

export interface UcmBundleManifest {
  format: 'ucm-bundle';
  schema_version: '1.0.0';
  exported_at: string;
  total_threads: number;
  projects: UcmBundleProjectEntry[];
}

export type ConflictResolution = 'skip' | 'overwrite' | 'copy';

export interface ImportArchiveResult {
  status: 'imported' | 'skipped';
  threadId: string;
  originalThreadId: string;
  title: string;
}

/**
 * Produces a filesystem-safe slug from an arbitrary title or project name.
 */
export function sanitizeFileSlug(value: string, fallback: string, maxLen = 40): string {
  const cleaned = (value || '')
    .replace(/[^a-zA-Z0-9_\-\s]/g, '')
    .trim()
    .slice(0, maxLen)
    .replace(/\s+/g, '_');
  return cleaned || fallback;
}

/**
 * Returns a deterministic, collision-resistant filename for a thread's .ucm.zip archive.
 */
export function buildThreadZipFilename(thread: ThreadMeta): string {
  const sanitizedTitle = sanitizeFileSlug(thread.title, 'thread');
  const safeIdPrefix = sanitizeFileSlug(thread.id, 'id', 16).slice(0, 8);
  return `${sanitizedTitle}_${safeIdPrefix}.ucm.zip`;
}

/**
 * Builds an in-memory .ucm.zip AdmZip archive for a single thread without showing UI dialogs.
 */
export async function buildUcmZipArchive(
  thread: ThreadMeta,
  brainWatcher: BrainWatcher,
  daemonClient?: DaemonClient,
  overrides?: StoredThreadOverride
): Promise<AdmZip> {
  const threadDir = thread.threadPath || path.join(brainWatcher.getPrimaryBrainDirectory(), thread.id);
  const zip = new AdmZip();

  const manifest: UcmManifest = {
    format: 'ucm-package',
    schema_version: '1.0.0',
    ucm_version: '0.4.1',
    session_id: thread.id,
    title: thread.title,
    agent_backend: thread.workspace?.name || 'antigravity',
    workspace: thread.workspace,
    overrides: overrides || (thread.pinned || thread.archived ? { pinned: thread.pinned, archived: thread.archived } : undefined),
    created_at: thread.createdAt,
    exported_at: new Date().toISOString(),
    metrics: thread.metrics,
  };

  zip.addFile(
    'manifest.json',
    Buffer.from(JSON.stringify(manifest, null, 2), 'utf-8'),
    'UCM Standard Package Manifest'
  );

  zip.addFile(
    'thread_meta.json',
    Buffer.from(JSON.stringify(thread, null, 2), 'utf-8'),
    'Legacy ThreadWeaver Metadata'
  );

  const transcript: ThreadStep[] = await brainWatcher.loadTranscript(thread.id);
  const markdownContent = generateReadableMarkdown(thread, transcript);
  zip.addFile(
    'conversation.md',
    Buffer.from(markdownContent, 'utf-8'),
    'Human-readable conversation transcript'
  );

  const transcriptPath = path.join(threadDir, '.system_generated', 'logs', 'transcript.jsonl');
  if (fs.existsSync(transcriptPath)) {
    zip.addLocalFile(transcriptPath, 'logs');
  }

  const fullTranscriptPath = path.join(threadDir, '.system_generated', 'logs', 'transcript_full.jsonl');
  if (fs.existsSync(fullTranscriptPath)) {
    zip.addLocalFile(fullTranscriptPath, 'logs');
  }

  for (const artifact of thread.artifacts) {
    if (fs.existsSync(artifact.absolutePath)) {
      const zipSubFolder = artifact.isScratch ? 'artifacts/scratch' : 'artifacts';
      zip.addLocalFile(artifact.absolutePath, zipSubFolder);
    }
  }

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

  return zip;
}

export async function exportUcmZip(
  thread: ThreadMeta,
  brainWatcher: BrainWatcher,
  daemonClient?: DaemonClient,
  storageService?: StorageService
): Promise<string | undefined> {
  const defaultFileName = buildThreadZipFilename(thread);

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

  const overrides = storageService?.getThreadOverride(thread.id);
  const zip = await buildUcmZipArchive(thread, brainWatcher, daemonClient, overrides);
  await zip.writeZipPromise(saveUri.fsPath);
  return saveUri.fsPath;
}

/**
 * Reads manifest/metadata from a .ucm.zip or legacy zip archive without extracting it.
 */
export function inspectThreadZipMetadata(zip: AdmZip): {
  threadId: string;
  title: string;
  manifest?: UcmManifest;
  meta?: Partial<ThreadMeta>;
} {
  const zipEntries = zip.getEntries();
  const manifestEntry = zipEntries.find((e) => e.entryName.replace(/\\/g, '/') === 'manifest.json');
  const metaEntry = zipEntries.find((e) => e.entryName.replace(/\\/g, '/') === 'thread_meta.json');

  let threadId = `imported_${Date.now()}`;
  let title = 'Imported Thread';
  let manifest: UcmManifest | undefined;
  let meta: Partial<ThreadMeta> | undefined;

  if (manifestEntry) {
    try {
      manifest = JSON.parse(manifestEntry.getData().toString('utf8')) as UcmManifest;
      if (manifest.session_id) {
        threadId = manifest.session_id;
      }
      if (manifest.title) {
        title = manifest.title;
      }
    } catch {
      // Fallback
    }
  }

  if (metaEntry) {
    try {
      meta = JSON.parse(metaEntry.getData().toString('utf8')) as Partial<ThreadMeta>;
      if (!manifestEntry) {
        if (meta.id) {
          threadId = meta.id;
        }
        if (meta.title) {
          title = meta.title;
        }
      }
    } catch {
      // Fallback
    }
  }

  const safeThreadId = threadId.replace(/[^a-zA-Z0-9_\-.]/g, '_') || `imported_${Date.now()}`;
  return { threadId: safeThreadId, title, manifest, meta };
}

/**
 * Extracts a single .ucm.zip (or legacy ThreadWeaver zip) into the primary brain directory.
 */
export async function extractUcmZipArchive(
  zip: AdmZip,
  brainWatcher: BrainWatcher,
  options?: {
    daemonClient?: DaemonClient;
    storageService?: StorageService;
    conflictResolution?: ConflictResolution;
    skipRefresh?: boolean;
  }
): Promise<ImportArchiveResult> {
  const zipEntries = zip.getEntries();
  const { threadId: originalThreadId, title, manifest, meta } = inspectThreadZipMetadata(zip);
  const targetBrainDir = brainWatcher.getPrimaryBrainDirectory();

  let targetThreadId = originalThreadId;
  let destThreadDir = path.join(targetBrainDir, targetThreadId);

  if (fs.existsSync(destThreadDir)) {
    const resolution = options?.conflictResolution || 'overwrite';
    if (resolution === 'skip') {
      return {
        status: 'skipped',
        threadId: targetThreadId,
        originalThreadId,
        title,
      };
    }
    if (resolution === 'copy') {
      let suffix = Date.now();
      while (fs.existsSync(path.join(targetBrainDir, `${originalThreadId}_copy_${suffix}`))) {
        suffix += 1;
      }
      targetThreadId = `${originalThreadId}_copy_${suffix}`;
      destThreadDir = path.join(targetBrainDir, targetThreadId);
    }
  }

  const logsDir = path.join(destThreadDir, '.system_generated', 'logs');
  if (!fs.existsSync(logsDir)) {
    fs.mkdirSync(logsDir, { recursive: true });
  }

  for (const entry of zipEntries) {
    if (entry.isDirectory) {
      continue;
    }

    const entryName = entry.entryName.replace(/\\/g, '/');

    if (entryName.startsWith('logs/')) {
      const fileName = path.basename(entryName);
      if (fileName) {
        fs.writeFileSync(path.join(logsDir, fileName), entry.getData());
      }
    } else if (entryName.startsWith('artifacts/scratch/')) {
      const scratchDir = path.join(destThreadDir, 'scratch');
      if (!fs.existsSync(scratchDir)) {
        fs.mkdirSync(scratchDir, { recursive: true });
      }
      const fileName = path.basename(entryName);
      if (fileName) {
        fs.writeFileSync(path.join(scratchDir, fileName), entry.getData());
      }
    } else if (entryName.startsWith('artifacts/')) {
      const fileName = path.basename(entryName);
      if (fileName) {
        fs.writeFileSync(path.join(destThreadDir, fileName), entry.getData());
      }
    } else if (entryName === 'thread_meta.json') {
      if (targetThreadId !== originalThreadId && meta) {
        const clonedMeta = { ...meta, id: targetThreadId, threadPath: destThreadDir, brainDir: targetBrainDir };
        fs.writeFileSync(path.join(destThreadDir, entryName), JSON.stringify(clonedMeta, null, 2), 'utf8');
      } else {
        fs.writeFileSync(path.join(destThreadDir, entryName), entry.getData());
      }
    } else if (entryName === 'manifest.json') {
      if (targetThreadId !== originalThreadId && manifest) {
        const clonedManifest = { ...manifest, session_id: targetThreadId };
        fs.writeFileSync(path.join(destThreadDir, entryName), JSON.stringify(clonedManifest, null, 2), 'utf8');
      } else {
        fs.writeFileSync(path.join(destThreadDir, entryName), entry.getData());
      }
    } else if (entryName === 'conversation.md') {
      fs.writeFileSync(path.join(destThreadDir, entryName), entry.getData());
    }
  }

  // Restore user overrides (customTitle, pinned, archived) if present
  if (options?.storageService) {
    const overrides = manifest?.overrides;
    if (overrides?.customTitle) {
      await options.storageService.setThreadTitle(targetThreadId, overrides.customTitle);
    }
    const existingOverride = options.storageService.getThreadOverride(targetThreadId);
    const shouldPin = overrides?.pinned ?? meta?.pinned;
    if (shouldPin !== undefined && !!existingOverride?.pinned !== !!shouldPin) {
      await options.storageService.togglePin(targetThreadId);
    }
    const shouldArchive = overrides?.archived ?? meta?.archived;
    if (shouldArchive !== undefined && !!existingOverride?.archived !== !!shouldArchive) {
      await options.storageService.toggleArchive(targetThreadId);
    }
  }

  // Restore into live UCM daemon if uir_graph.json is included
  const graphEntry = zipEntries.find((e) => e.entryName.replace(/\\/g, '/') === 'uir_graph.json');
  const daemonClient = options?.daemonClient;
  if (graphEntry && daemonClient && daemonClient.running) {
    try {
      const nodes = JSON.parse(graphEntry.getData().toString('utf8'));
      if (Array.isArray(nodes) && nodes.length > 0) {
        await daemonClient.httpPost(`/v1/sessions/${encodeURIComponent(targetThreadId)}/nodes`, nodes);
      }
    } catch {
      // Continue even if graph sync is skipped
    }
  }

  if (!options?.skipRefresh) {
    await brainWatcher.refresh();
  }

  return {
    status: 'imported',
    threadId: targetThreadId,
    originalThreadId,
    title,
  };
}

export async function importUcmZip(
  brainWatcher: BrainWatcher,
  daemonClient?: DaemonClient,
  storageService?: StorageService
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
  if (zip.getEntries().some((e) => e.entryName.replace(/\\/g, '/') === 'bundle_manifest.json')) {
    throw new Error(
      'Selected file is a multi-thread .ucm-bundle.zip archive. Use "ThreadWeaver: Bulk Import Threads" to import bundles.'
    );
  }
  const result = await extractUcmZipArchive(zip, brainWatcher, {
    daemonClient,
    storageService,
    conflictResolution: 'overwrite',
  });

  return result.threadId;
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
