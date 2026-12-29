import * as crypto from 'crypto';
import * as fs from 'fs';
import * as path from 'path';
import * as vscode from 'vscode';
import AdmZip from 'adm-zip';
import { ThreadMeta, WorkspaceDetails } from '../models/thread';
import { BrainWatcher } from '../services/brainWatcher';
import { DaemonClient } from '../client/daemonClient';
import { StorageService } from '../services/storageService';
import {
  buildThreadZipFilename,
  buildUcmZipArchive,
  ConflictResolution,
  extractUcmZipArchive,
  ImportArchiveResult,
  inspectThreadZipMetadata,
  pickSingleTargetWorkspace,
  sanitizeFileSlug,
  UcmBundleManifest,
  UcmBundleProjectEntry,
} from './exportZip';

export interface InspectedImportItem {
  sourceLabel: string;
  threadId: string;
  title: string;
  sourceProjectKey: string;
  sourceProjectName: string;
  sourceWorkspace?: WorkspaceDetails | null;
}

export interface SourceProjectSummary {
  key: string;
  name: string;
  path?: string;
  isUnassigned: boolean;
  threadCount: number;
}

export interface ProjectThreadGroup {
  key: string;
  slug: string;
  name: string;
  isUnassigned: boolean;
  isCurrent: boolean;
  workspace?: WorkspaceDetails;
  threads: ThreadMeta[];
}

export interface BulkExportResult {
  mode: 'bundle' | 'folders';
  outputPath: string;
  totalThreads: number;
  projectCount: number;
  cancelled: boolean;
}

export interface BulkImportSummary {
  imported: ImportArchiveResult[];
  skipped: ImportArchiveResult[];
  filteredOut: number;
  failed: Array<{ source: string; error: string }>;
  ignored: string[];
  cancelled: boolean;
}

export type BulkConflictAction = ConflictResolution | 'skip-all' | 'overwrite-all' | 'copy-all' | 'cancel';

export function normalizeWorkspaceKeyFromDetails(ws?: WorkspaceDetails | null): {
  key: string;
  name: string;
  isUnassigned: boolean;
} {
  if (ws?.path) {
    const normalized = path.normalize(ws.path).toLowerCase().replace(/[\/\\]+$/, '');
    return {
      key: `path:${normalized}`,
      name: ws.name || path.basename(ws.path) || ws.path,
      isUnassigned: false,
    };
  }
  if (ws?.name) {
    return {
      key: `name:${ws.name.trim().toLowerCase()}`,
      name: ws.name.trim(),
      isUnassigned: false,
    };
  }
  return {
    key: '_unassigned',
    name: 'Unassigned / General',
    isUnassigned: true,
  };
}

function normalizeWorkspaceKey(thread: ThreadMeta): {
  key: string;
  name: string;
  isUnassigned: boolean;
} {
  return normalizeWorkspaceKeyFromDetails(thread.workspace);
}

/**
 * Groups threads deterministically by workspace/project with collision-safe folder slugs.
 * Current workspace appears first, followed by alphabetical external workspaces, then Unassigned.
 */
export function groupThreadsByProject(threads: ThreadMeta[]): ProjectThreadGroup[] {
  const map = new Map<string, ProjectThreadGroup>();

  for (const thread of threads) {
    const { key, name, isUnassigned } = normalizeWorkspaceKey(thread);
    let group = map.get(key);
    if (!group) {
      group = {
        key,
        slug: isUnassigned ? '_unassigned' : sanitizeFileSlug(name, 'project', 48),
        name,
        isUnassigned,
        isCurrent: !!thread.workspace?.isCurrent,
        workspace: thread.workspace,
        threads: [],
      };
      map.set(key, group);
    } else {
      if (thread.workspace?.isCurrent) {
        group.isCurrent = true;
      }
      if (!group.workspace && thread.workspace) {
        group.workspace = thread.workspace;
      }
    }
    group.threads.push(thread);
  }

  const groups = Array.from(map.values()).sort((a, b) => {
    if (a.isUnassigned !== b.isUnassigned) {
      return a.isUnassigned ? 1 : -1;
    }
    if (a.isCurrent !== b.isCurrent) {
      return a.isCurrent ? -1 : 1;
    }
    return a.name.localeCompare(b.name, undefined, { sensitivity: 'base' });
  });

  // Disambiguate colliding project folder slugs (e.g. two different repos named "app")
  const seenSlugs = new Map<string, number>();
  for (const g of groups) {
    if (g.isUnassigned) {
      continue;
    }
    const baseSlug = g.slug;
    const count = seenSlugs.get(baseSlug) || 0;
    seenSlugs.set(baseSlug, count + 1);
    if (count > 0) {
      const shortHash = crypto.createHash('sha1').update(g.key).digest('hex').slice(0, 6);
      g.slug = `${baseSlug}_${shortHash}`;
    }
  }

  return groups;
}

function allocateUniqueArchiveName(thread: ThreadMeta, usedNames: Set<string>): string {
  const baseName = buildThreadZipFilename(thread);
  if (!usedNames.has(baseName)) {
    usedNames.add(baseName);
    return baseName;
  }
  const stem = baseName.replace(/\.ucm\.zip$/i, '');
  let idx = 2;
  while (usedNames.has(`${stem}_${idx}.ucm.zip`)) {
    idx += 1;
  }
  const unique = `${stem}_${idx}.ucm.zip`;
  usedNames.add(unique);
  return unique;
}

/**
 * Exports threads into a single hierarchical `.ucm-bundle.zip` organized by project folders.
 */
export async function exportThreadsAsBundle(
  threads: ThreadMeta[],
  targetZipPath: string,
  brainWatcher: BrainWatcher,
  options?: {
    daemonClient?: DaemonClient;
    storageService?: StorageService;
    onProgress?: (done: number, total: number, thread: ThreadMeta, project: ProjectThreadGroup) => void;
    cancellationToken?: vscode.CancellationToken;
  }
): Promise<BulkExportResult> {
  const groups = groupThreadsByProject(threads);
  const bundleZip = new AdmZip();
  const projectEntries: UcmBundleProjectEntry[] = [];

  let processed = 0;
  const total = threads.length;
  let cancelled = false;

  for (const group of groups) {
    if (options?.cancellationToken?.isCancellationRequested) {
      cancelled = true;
      break;
    }

    const usedNames = new Set<string>();
    const projectEntry: UcmBundleProjectEntry = {
      slug: group.slug,
      name: group.name,
      path: group.workspace?.path,
      uri: group.workspace?.uri,
      corpus: group.workspace?.corpus,
      threads: [],
    };

    for (const thread of group.threads) {
      if (options?.cancellationToken?.isCancellationRequested) {
        cancelled = true;
        break;
      }

      const fileName = allocateUniqueArchiveName(thread, usedNames);
      const archivePath = `projects/${group.slug}/${fileName}`;
      const overrides = options?.storageService?.getThreadOverride(thread.id);
      const threadZip = await buildUcmZipArchive(thread, brainWatcher, options?.daemonClient, overrides);

      bundleZip.addFile(archivePath, threadZip.toBuffer(), `${group.name}: ${thread.title}`);
      projectEntry.threads.push({
        session_id: thread.id,
        title: thread.title,
        archive_path: archivePath,
      });

      processed += 1;
      options?.onProgress?.(processed, total, thread, group);
    }

    if (projectEntry.threads.length > 0) {
      bundleZip.addFile(
        `projects/${group.slug}/project_meta.json`,
        Buffer.from(
          JSON.stringify(
            {
              slug: group.slug,
              name: group.name,
              workspace: group.workspace || null,
              thread_count: projectEntry.threads.length,
            },
            null,
            2
          ),
          'utf-8'
        )
      );
      projectEntries.push(projectEntry);
    }
  }

  if (cancelled) {
    return {
      mode: 'bundle',
      outputPath: targetZipPath,
      totalThreads: processed,
      projectCount: projectEntries.length,
      cancelled: true,
    };
  }

  const bundleManifest: UcmBundleManifest = {
    format: 'ucm-bundle',
    schema_version: '1.0.0',
    exported_at: new Date().toISOString(),
    total_threads: processed,
    projects: projectEntries,
  };

  bundleZip.addFile(
    'bundle_manifest.json',
    Buffer.from(JSON.stringify(bundleManifest, null, 2), 'utf-8'),
    'UCM Project-Wise Bundle Manifest'
  );

  await bundleZip.writeZipPromise(targetZipPath);

  return {
    mode: 'bundle',
    outputPath: targetZipPath,
    totalThreads: processed,
    projectCount: projectEntries.length,
    cancelled: false,
  };
}

/**
 * Exports threads directly to `<targetDir>/<project_slug>/<thread>.ucm.zip` folders on disk.
 */
export async function exportThreadsToProjectFolders(
  threads: ThreadMeta[],
  targetDir: string,
  brainWatcher: BrainWatcher,
  options?: {
    daemonClient?: DaemonClient;
    storageService?: StorageService;
    onProgress?: (done: number, total: number, thread: ThreadMeta, project: ProjectThreadGroup) => void;
    cancellationToken?: vscode.CancellationToken;
  }
): Promise<BulkExportResult> {
  const groups = groupThreadsByProject(threads);
  let processed = 0;
  const total = threads.length;
  let exportedProjects = 0;
  let cancelled = false;

  if (!fs.existsSync(targetDir)) {
    fs.mkdirSync(targetDir, { recursive: true });
  }

  for (const group of groups) {
    if (options?.cancellationToken?.isCancellationRequested) {
      cancelled = true;
      break;
    }

    const projectDir = path.join(targetDir, group.slug);
    if (!fs.existsSync(projectDir)) {
      fs.mkdirSync(projectDir, { recursive: true });
    }

    fs.writeFileSync(
      path.join(projectDir, 'project_meta.json'),
      JSON.stringify(
        {
          slug: group.slug,
          name: group.name,
          workspace: group.workspace || null,
          exported_at: new Date().toISOString(),
          thread_count: group.threads.length,
        },
        null,
        2
      ),
      'utf-8'
    );

    const usedNames = new Set<string>();
    for (const thread of group.threads) {
      if (options?.cancellationToken?.isCancellationRequested) {
        cancelled = true;
        break;
      }

      const fileName = allocateUniqueArchiveName(thread, usedNames);
      const outPath = path.join(projectDir, fileName);
      const overrides = options?.storageService?.getThreadOverride(thread.id);
      const threadZip = await buildUcmZipArchive(thread, brainWatcher, options?.daemonClient, overrides);
      await threadZip.writeZipPromise(outPath);

      processed += 1;
      options?.onProgress?.(processed, total, thread, group);
    }

    exportedProjects += 1;
  }

  return {
    mode: 'folders',
    outputPath: targetDir,
    totalThreads: processed,
    projectCount: exportedProjects,
    cancelled,
  };
}

/**
 * Recursively collects `.zip` / `.ucm.zip` / `.ucm-bundle.zip` files under a directory.
 */
export function collectZipFilesInDirectory(dirPath: string): string[] {
  const results: string[] = [];
  if (!fs.existsSync(dirPath)) {
    return results;
  }

  const walk = (current: string) => {
    const entries = fs.readdirSync(current, { withFileTypes: true });
    for (const entry of entries) {
      if (entry.name.startsWith('.') || entry.name === 'node_modules') {
        continue;
      }
      const fullPath = path.join(current, entry.name);
      if (entry.isDirectory()) {
        walk(fullPath);
      } else if (entry.isFile() && entry.name.toLowerCase().endsWith('.zip')) {
        results.push(fullPath);
      }
    }
  };

  walk(dirPath);
  return results.sort();
}

export function inspectZipType(zip: AdmZip): 'bundle' | 'thread' | 'unknown' {
  const names = new Set(zip.getEntries().map((e) => e.entryName.replace(/\\/g, '/')));
  if (names.has('bundle_manifest.json')) {
    return 'bundle';
  }
  if (names.has('manifest.json') || names.has('thread_meta.json') || names.has('logs/transcript.jsonl')) {
    return 'thread';
  }
  for (const n of names) {
    if (n.startsWith('projects/') && n.toLowerCase().endsWith('.zip')) {
      return 'bundle';
    }
  }
  return 'unknown';
}

function collectThreadZipsFromBundle(bundleZip: AdmZip, sourcePath: string): Array<{ label: string; zip: AdmZip }> {
  const entries = bundleZip.getEntries();
  const manifestEntry = entries.find((e) => e.entryName.replace(/\\/g, '/') === 'bundle_manifest.json');
  const collected: Array<{ label: string; zip: AdmZip }> = [];
  const seenArchivePaths = new Set<string>();

  if (manifestEntry) {
    try {
      const bundleManifest = JSON.parse(manifestEntry.getData().toString('utf8')) as UcmBundleManifest;
      for (const proj of bundleManifest.projects || []) {
        for (const ref of proj.threads || []) {
          const normalizedRef = ref.archive_path.replace(/\\/g, '/');
          const innerEntry = entries.find((e) => e.entryName.replace(/\\/g, '/') === normalizedRef);
          if (innerEntry) {
            seenArchivePaths.add(normalizedRef);
            collected.push({
              label: `${path.basename(sourcePath)}::${normalizedRef}`,
              zip: new AdmZip(innerEntry.getData()),
            });
          }
        }
      }
    } catch {
      // Fallback to scanning zip entries below
    }
  }

  for (const entry of entries) {
    if (entry.isDirectory) {
      continue;
    }
    const normalized = entry.entryName.replace(/\\/g, '/');
    if (normalized.toLowerCase().endsWith('.zip') && !seenArchivePaths.has(normalized)) {
      collected.push({
        label: `${path.basename(sourcePath)}::${normalized}`,
        zip: new AdmZip(entry.getData()),
      });
    }
  }

  return collected;
}

/**
 * Scans zip/bundle inputs in memory and returns discovered threads grouped by source project.
 */
export function inspectImportSources(zipPaths: string[]): {
  items: InspectedImportItem[];
  projects: SourceProjectSummary[];
  ignored: string[];
  failed: Array<{ source: string; error: string }>;
} {
  const items: InspectedImportItem[] = [];
  const projectMap = new Map<string, SourceProjectSummary>();
  const ignored: string[] = [];
  const failed: Array<{ source: string; error: string }> = [];

  const recordZip = (zip: AdmZip, sourceLabel: string) => {
    const meta = inspectThreadZipMetadata(zip);
    const { key, name, isUnassigned } = normalizeWorkspaceKeyFromDetails(meta.workspace);
    items.push({
      sourceLabel,
      threadId: meta.threadId,
      title: meta.title,
      sourceProjectKey: key,
      sourceProjectName: name,
      sourceWorkspace: meta.workspace,
    });
    const existing = projectMap.get(key);
    if (existing) {
      existing.threadCount += 1;
    } else {
      projectMap.set(key, {
        key,
        name,
        path: meta.workspace?.path,
        isUnassigned,
        threadCount: 1,
      });
    }
  };

  for (const zipPath of zipPaths) {
    try {
      const zip = new AdmZip(zipPath);
      const kind = inspectZipType(zip);
      if (kind === 'bundle') {
        const innerZips = collectThreadZipsFromBundle(zip, zipPath);
        if (innerZips.length === 0) {
          ignored.push(zipPath);
          continue;
        }
        for (const inner of innerZips) {
          recordZip(inner.zip, inner.label);
        }
      } else if (kind === 'thread') {
        recordZip(zip, zipPath);
      } else {
        ignored.push(zipPath);
      }
    } catch (err: any) {
      failed.push({ source: zipPath, error: err?.message || String(err) });
    }
  }

  const projects = Array.from(projectMap.values()).sort((a, b) => {
    if (a.isUnassigned !== b.isUnassigned) {
      return a.isUnassigned ? 1 : -1;
    }
    return a.name.localeCompare(b.name, undefined, { sensitivity: 'base' });
  });

  return { items, projects, ignored, failed };
}

/**
 * Imports multiple archive files (individual `.ucm.zip` or `.ucm-bundle.zip`) with conflict handling
 * and optional project filtering + target project remapping.
 */
export async function importArchivesBatch(
  zipPaths: string[],
  brainWatcher: BrainWatcher,
  options?: {
    daemonClient?: DaemonClient;
    storageService?: StorageService;
    filterSourceProjectKeys?: Set<string>;
    resolveTargetWorkspace?: (item: InspectedImportItem) => WorkspaceDetails | null | undefined;
    resolveConflict?: (threadId: string, title: string) => Promise<BulkConflictAction>;
    onProgress?: (label: string) => void;
    cancellationToken?: vscode.CancellationToken;
  }
): Promise<BulkImportSummary> {
  const summary: BulkImportSummary = {
    imported: [],
    skipped: [],
    filteredOut: 0,
    failed: [],
    ignored: [],
    cancelled: false,
  };

  let stickyConflictPolicy: ConflictResolution | undefined;
  const primaryBrainDir = brainWatcher.getPrimaryBrainDirectory();

  const processSingleThreadZip = async (zip: AdmZip, label: string) => {
    if (options?.cancellationToken?.isCancellationRequested) {
      summary.cancelled = true;
      return;
    }

    try {
      const meta = inspectThreadZipMetadata(zip);
      const { key, name } = normalizeWorkspaceKeyFromDetails(meta.workspace);

      if (options?.filterSourceProjectKeys && !options.filterSourceProjectKeys.has(key)) {
        summary.filteredOut += 1;
        return;
      }

      const inspectedItem: InspectedImportItem = {
        sourceLabel: label,
        threadId: meta.threadId,
        title: meta.title,
        sourceProjectKey: key,
        sourceProjectName: name,
        sourceWorkspace: meta.workspace,
      };
      const targetWorkspace = options?.resolveTargetWorkspace
        ? options.resolveTargetWorkspace(inspectedItem)
        : undefined;

      const targetDir = path.join(primaryBrainDir, meta.threadId);
      let conflictResolution: ConflictResolution = 'overwrite';

      if (fs.existsSync(targetDir)) {
        if (stickyConflictPolicy) {
          conflictResolution = stickyConflictPolicy;
        } else if (options?.resolveConflict) {
          const choice = await options.resolveConflict(meta.threadId, meta.title);
          if (choice === 'cancel') {
            summary.cancelled = true;
            return;
          }
          if (choice === 'skip-all') {
            stickyConflictPolicy = 'skip';
            conflictResolution = 'skip';
          } else if (choice === 'overwrite-all') {
            stickyConflictPolicy = 'overwrite';
            conflictResolution = 'overwrite';
          } else if (choice === 'copy-all') {
            stickyConflictPolicy = 'copy';
            conflictResolution = 'copy';
          } else {
            conflictResolution = choice;
          }
        }
      }

      options?.onProgress?.(meta.title || meta.threadId);

      const res = await extractUcmZipArchive(zip, brainWatcher, {
        daemonClient: options?.daemonClient,
        storageService: options?.storageService,
        conflictResolution,
        targetWorkspace,
        skipRefresh: true,
      });

      if (res.status === 'skipped') {
        summary.skipped.push(res);
      } else {
        summary.imported.push(res);
      }
    } catch (err: any) {
      summary.failed.push({
        source: label,
        error: err?.message || String(err),
      });
    }
  };

  for (const zipPath of zipPaths) {
    if (options?.cancellationToken?.isCancellationRequested || summary.cancelled) {
      summary.cancelled = true;
      break;
    }

    try {
      const zip = new AdmZip(zipPath);
      const kind = inspectZipType(zip);

      if (kind === 'bundle') {
        const innerZips = collectThreadZipsFromBundle(zip, zipPath);
        if (innerZips.length === 0) {
          summary.ignored.push(zipPath);
          continue;
        }
        for (const inner of innerZips) {
          if (summary.cancelled) {
            break;
          }
          await processSingleThreadZip(inner.zip, inner.label);
        }
      } else if (kind === 'thread') {
        await processSingleThreadZip(zip, zipPath);
      } else {
        summary.ignored.push(zipPath);
      }
    } catch (err: any) {
      summary.failed.push({
        source: zipPath,
        error: err?.message || String(err),
      });
    }
  }

  if (summary.imported.length > 0) {
    await brainWatcher.refresh();
  }

  return summary;
}

/**
 * Prompts the user to select threads (grouped project-wise) when none were pre-selected in the TreeView.
 */
async function promptProjectWiseThreadSelection(threads: ThreadMeta[]): Promise<ThreadMeta[] | undefined> {
  const groups = groupThreadsByProject(threads);
  const currentThreads = threads.filter((t) => t.workspace?.isCurrent);

  type ScopeOption = vscode.QuickPickItem & { mode: 'all' | 'current' | 'projects' | 'individual' };
  const scopeItems: ScopeOption[] = [
    {
      label: '$(folder-library) Select by Project...',
      description: `${groups.length} project group(s)`,
      detail: 'Pick one or more projects/workspaces to export all their threads',
      mode: 'projects',
    },
    {
      label: '$(checklist) Pick Individual Threads...',
      description: `${threads.length} total thread(s)`,
      detail: 'Multi-select specific threads grouped by project',
      mode: 'individual',
    },
    {
      label: '$(archive) Export All Threads',
      description: `${threads.length} thread(s) across ${groups.length} project(s)`,
      mode: 'all',
    },
  ];

  if (currentThreads.length > 0) {
    scopeItems.splice(1, 0, {
      label: '$(folder-active) Export Current Workspace Threads',
      description: `${currentThreads.length} thread(s)`,
      mode: 'current',
    });
  }

  const scopePick = await vscode.window.showQuickPick(scopeItems, {
    placeHolder: 'Choose what to include in Project-Wise Bulk Export',
  });
  if (!scopePick) {
    return undefined;
  }

  if (scopePick.mode === 'all') {
    return threads;
  }
  if (scopePick.mode === 'current') {
    return currentThreads;
  }

  if (scopePick.mode === 'projects') {
    const pickedGroups = await vscode.window.showQuickPick(
      groups.map((g) => ({
        label: `${g.isCurrent ? '$(folder-active)' : g.isUnassigned ? '$(inbox)' : '$(folder)'} ${g.name}`,
        description: `${g.threads.length} thread${g.threads.length === 1 ? '' : 's'}`,
        detail: g.workspace?.path || (g.isUnassigned ? 'Threads without a linked workspace' : undefined),
        picked: g.isCurrent,
        group: g,
      })),
      {
        canPickMany: true,
        placeHolder: 'Select project(s) to export',
      }
    );
    if (!pickedGroups || pickedGroups.length === 0) {
      return undefined;
    }
    return pickedGroups.flatMap((p) => p.group.threads);
  }

  // Individual thread multi-select grouped by project separators
  type ThreadPickItem = vscode.QuickPickItem & { thread?: ThreadMeta };
  const groupedItems: ThreadPickItem[] = [];
  for (const g of groups) {
    groupedItems.push({
      label: `${g.name} (${g.threads.length})`,
      kind: vscode.QuickPickItemKind.Separator,
    });
    for (const t of g.threads) {
      groupedItems.push({
        label: `${t.pinned ? '📌 ' : ''}${t.title}`,
        description: `~${t.metrics.tokenFormatted} tokens • ${t.metrics.stepCount} steps`,
        detail: `ID: ${t.id} • Updated: ${new Date(t.updatedAt).toLocaleString()}`,
        thread: t,
      });
    }
  }

  const pickedThreads = await vscode.window.showQuickPick(groupedItems, {
    canPickMany: true,
    matchOnDescription: true,
    matchOnDetail: true,
    placeHolder: 'Select threads to export (grouped by project)',
  });
  if (!pickedThreads) {
    return undefined;
  }
  return pickedThreads.map((p) => p.thread).filter((t): t is ThreadMeta => !!t);
}

/**
 * Interactive VS Code command handler for Project-Wise Bulk Export.
 */
export async function runBulkExportCommand(
  brainWatcher: BrainWatcher,
  daemonClient?: DaemonClient,
  storageService?: StorageService,
  preselectedThreads?: ThreadMeta[]
): Promise<BulkExportResult | undefined> {
  const allThreads = brainWatcher.getThreads();
  if (allThreads.length === 0) {
    vscode.window.showWarningMessage('ThreadWeaver: No threads available to export.');
    return undefined;
  }

  const targetThreads =
    preselectedThreads && preselectedThreads.length > 0
      ? preselectedThreads
      : await promptProjectWiseThreadSelection(allThreads);

  if (!targetThreads || targetThreads.length === 0) {
    return undefined;
  }

  const groups = groupThreadsByProject(targetThreads);

  const layoutPick = await vscode.window.showQuickPick(
    [
      {
        label: '$(file-zip) Single Project-Wise Bundle (.ucm-bundle.zip)',
        description: `${targetThreads.length} thread(s) in ${groups.length} project folder(s) inside one archive`,
        mode: 'bundle' as const,
      },
      {
        label: '$(folder-opened) Project-Wise Folder Tree',
        description: 'Write <Project>/<thread>.ucm.zip files directly into a chosen folder',
        mode: 'folders' as const,
      },
    ],
    {
      placeHolder: `Select export layout for ${targetThreads.length} thread(s) across ${groups.length} project(s)`,
    }
  );
  if (!layoutPick) {
    return undefined;
  }

  let result: BulkExportResult | undefined;

  if (layoutPick.mode === 'bundle') {
    const dateStamp = new Date().toISOString().slice(0, 10);
    const defaultName =
      groups.length === 1
        ? `${groups[0].slug}_threads_${dateStamp}.ucm-bundle.zip`
        : `threadweaver_backup_${dateStamp}.ucm-bundle.zip`;

    const saveUri = await vscode.window.showSaveDialog({
      defaultUri: vscode.Uri.file(defaultName),
      filters: {
        'UCM Bundle Archive': ['zip'],
      },
      title: 'Save Project-Wise Thread Bundle (.ucm-bundle.zip)',
    });
    if (!saveUri) {
      return undefined;
    }

    result = await vscode.window.withProgress(
      {
        location: vscode.ProgressLocation.Notification,
        title: 'ThreadWeaver: Exporting Project-Wise Bundle...',
        cancellable: true,
      },
      async (progress, token) => {
        const total = targetThreads.length;
        return exportThreadsAsBundle(targetThreads, saveUri.fsPath, brainWatcher, {
          daemonClient,
          storageService,
          cancellationToken: token,
          onProgress: (done, _total, thread, proj) => {
            progress.report({
              increment: (1 / total) * 100,
              message: `${done}/${total} (${proj.name}: ${thread.title.slice(0, 28)})`,
            });
          },
        });
      }
    );
  } else {
    const folderUris = await vscode.window.showOpenDialog({
      canSelectFiles: false,
      canSelectFolders: true,
      canSelectMany: false,
      openLabel: 'Export Here',
      title: 'Select Destination Folder for Project-Wise Thread Backups',
    });
    if (!folderUris || folderUris.length === 0) {
      return undefined;
    }

    result = await vscode.window.withProgress(
      {
        location: vscode.ProgressLocation.Notification,
        title: 'ThreadWeaver: Exporting Threads to Project Folders...',
        cancellable: true,
      },
      async (progress, token) => {
        const total = targetThreads.length;
        return exportThreadsToProjectFolders(targetThreads, folderUris[0].fsPath, brainWatcher, {
          daemonClient,
          storageService,
          cancellationToken: token,
          onProgress: (done, _total, thread, proj) => {
            progress.report({
              increment: (1 / total) * 100,
              message: `${done}/${total} (${proj.name}: ${thread.title.slice(0, 28)})`,
            });
          },
        });
      }
    );
  }

  if (!result) {
    return undefined;
  }
  if (result.cancelled) {
    vscode.window.showWarningMessage('ThreadWeaver: Bulk export was cancelled.');
    return result;
  }

  const revealLabel = 'Show in File Manager';
  const msg = `Exported ${result.totalThreads} thread(s) across ${result.projectCount} project(s).`;
  const clicked = await vscode.window.showInformationMessage(msg, revealLabel);
  if (clicked === revealLabel) {
    vscode.commands.executeCommand('revealFileInOS', vscode.Uri.file(result.outputPath));
  }

  return result;
}

/**
 * Interactive VS Code command handler for Bulk Import (multi-file, bundle, or folder scan).
 */
export async function runBulkImportCommand(
  brainWatcher: BrainWatcher,
  daemonClient?: DaemonClient,
  storageService?: StorageService
): Promise<BulkImportSummary | undefined> {
  const sourcePick = await vscode.window.showQuickPick(
    [
      {
        label: '$(files) Select Archive File(s) (.zip / .ucm.zip / .ucm-bundle.zip)',
        description: 'Pick one or multiple thread archives or project bundles',
        mode: 'files' as const,
      },
      {
        label: '$(folder-opened) Scan Backup Folder',
        description: 'Recursively import all .ucm.zip / .zip archives grouped in a folder',
        mode: 'folder' as const,
      },
    ],
    {
      placeHolder: 'Choose Bulk Import source',
    }
  );
  if (!sourcePick) {
    return undefined;
  }

  let zipPaths: string[] = [];
  if (sourcePick.mode === 'files') {
    const fileUris = await vscode.window.showOpenDialog({
      canSelectFiles: true,
      canSelectFolders: false,
      canSelectMany: true,
      filters: {
        'UCM / Thread Archives': ['zip'],
      },
      title: 'Select Thread Archives or Bundles to Import',
    });
    if (!fileUris || fileUris.length === 0) {
      return undefined;
    }
    zipPaths = fileUris.map((u) => u.fsPath);
  } else {
    const folderUris = await vscode.window.showOpenDialog({
      canSelectFiles: false,
      canSelectFolders: true,
      canSelectMany: false,
      openLabel: 'Import from Folder',
      title: 'Select Backup Folder Containing Project Subfolders / Archives',
    });
    if (!folderUris || folderUris.length === 0) {
      return undefined;
    }
    zipPaths = collectZipFilesInDirectory(folderUris[0].fsPath);
    if (zipPaths.length === 0) {
      vscode.window.showWarningMessage('ThreadWeaver: No .zip / .ucm.zip archives found in the selected folder.');
      return undefined;
    }
  }

  // Pre-flight inspect archives to support source project filtering & target workspace remapping
  const inspected = inspectImportSources(zipPaths);
  if (inspected.items.length === 0) {
    if (inspected.failed.length > 0) {
      vscode.window.showWarningMessage(
        `ThreadWeaver: Failed to inspect archive(s): ${inspected.failed[0].error}`
      );
    } else {
      vscode.window.showWarningMessage(
        'ThreadWeaver: No valid ThreadWeaver / UCM thread archives found.'
      );
    }
    return undefined;
  }

  let selectedProjects = inspected.projects;
  let filterSourceProjectKeys: Set<string> | undefined;

  if (inspected.projects.length > 1) {
    const scopeChoice = await vscode.window.showQuickPick(
      [
        {
          label: `$(archive) Import All Projects (${inspected.items.length} threads across ${inspected.projects.length} projects)`,
          mode: 'all' as const,
        },
        {
          label: '$(filter) Select Specific Projects from Archive(s)...',
          description: 'Filter which source projects to import',
          mode: 'filter' as const,
        },
      ],
      {
        placeHolder: `Found ${inspected.items.length} thread(s) across ${inspected.projects.length} project(s)`,
      }
    );
    if (!scopeChoice) {
      return undefined;
    }

    if (scopeChoice.mode === 'filter') {
      const pickedProjects = await vscode.window.showQuickPick(
        inspected.projects.map((p) => ({
          label: `${p.isUnassigned ? '$(inbox)' : '$(folder)'} ${p.name}`,
          description: `${p.threadCount} thread${p.threadCount === 1 ? '' : 's'}`,
          detail: p.path || undefined,
          picked: true,
          project: p,
        })),
        {
          canPickMany: true,
          placeHolder: 'Check the source project(s) you want to import',
        }
      );
      if (!pickedProjects || pickedProjects.length === 0) {
        return undefined;
      }
      selectedProjects = pickedProjects.map((p) => p.project);
      filterSourceProjectKeys = new Set(selectedProjects.map((p) => p.key));
    }
  }

  const selectedCount = selectedProjects.reduce((acc, p) => acc + p.threadCount, 0);
  const extraOptions =
    selectedProjects.length > 1
      ? [
          {
            label: '$(split-horizontal) Remap Project-by-Project...',
            description: `Map each of the ${selectedProjects.length} source projects to a local folder or workspace`,
            extraId: 'remap-each',
          },
        ]
      : undefined;

  const targetPick = await pickSingleTargetWorkspace(brainWatcher, {
    placeHolder: `Where should the ${selectedCount} imported thread(s) be assigned on this machine?`,
    includeKeepOriginal: true,
    keepOriginalDescription:
      selectedProjects.length === 1
        ? selectedProjects[0].path || selectedProjects[0].name
        : `Keep each thread's original project metadata`,
    extraOptions,
  });

  if (targetPick.cancelled) {
    return undefined;
  }

  let resolveTargetWorkspace: ((item: InspectedImportItem) => WorkspaceDetails | null | undefined) | undefined;

  if (targetPick.extraId === 'remap-each') {
    const perProjectMap = new Map<string, WorkspaceDetails | null | undefined>();
    for (let i = 0; i < selectedProjects.length; i++) {
      const sp = selectedProjects[i];
      const perPick = await pickSingleTargetWorkspace(brainWatcher, {
        placeHolder: `[${i + 1}/${selectedProjects.length}] Map source project "${sp.name}" (${sp.threadCount} thread${sp.threadCount === 1 ? '' : 's'})`,
        includeKeepOriginal: true,
        keepOriginalDescription: sp.path || sp.name,
      });
      if (perPick.cancelled) {
        return undefined;
      }
      perProjectMap.set(sp.key, perPick.mode === 'remap' ? perPick.workspace : undefined);
    }
    resolveTargetWorkspace = (item) => perProjectMap.get(item.sourceProjectKey);
  } else if (targetPick.mode === 'remap') {
    const fixedWorkspace = targetPick.workspace;
    resolveTargetWorkspace = () => fixedWorkspace;
  }

  const resolveConflict = async (threadId: string, title: string): Promise<BulkConflictAction> => {
    const pick = await vscode.window.showQuickPick(
      [
        { label: '$(debug-step-over) Skip', description: 'Keep existing local thread', action: 'skip' as const },
        { label: '$(debug-continue) Skip All Conflicts', description: 'Skip this and any remaining duplicates', action: 'skip-all' as const },
        { label: '$(replace-all) Overwrite', description: 'Replace local thread files', action: 'overwrite' as const },
        { label: '$(sync) Overwrite All Conflicts', description: 'Replace this and any remaining duplicates', action: 'overwrite-all' as const },
        { label: '$(files) Import as Copy', description: 'Import under a new thread ID', action: 'copy' as const },
        { label: '$(copy) Import All Conflicts as Copies', description: 'Clone this and any remaining duplicates', action: 'copy-all' as const },
        { label: '$(close) Cancel Import', description: 'Stop importing remaining archives', action: 'cancel' as const },
      ],
      {
        placeHolder: `Thread "${title}" (${threadId}) already exists. How should ThreadWeaver handle it?`,
      }
    );
    return pick?.action ?? 'cancel';
  };

  const summary = await vscode.window.withProgress(
    {
      location: vscode.ProgressLocation.Notification,
      title: 'ThreadWeaver: Importing Threads...',
      cancellable: true,
    },
    async (progress, token) => {
      return importArchivesBatch(zipPaths, brainWatcher, {
        daemonClient,
        storageService,
        filterSourceProjectKeys,
        resolveTargetWorkspace,
        resolveConflict,
        cancellationToken: token,
        onProgress: (label) => {
          progress.report({ message: label });
        },
      });
    }
  );

  const parts = [`Imported ${summary.imported.length}`];
  if (summary.skipped.length > 0) {
    parts.push(`skipped ${summary.skipped.length}`);
  }
  if (summary.failed.length > 0) {
    parts.push(`failed ${summary.failed.length}`);
  }
  if (summary.ignored.length > 0) {
    parts.push(`ignored ${summary.ignored.length} non-UCM zip(s)`);
  }

  const summaryText = `ThreadWeaver Bulk Import: ${parts.join(', ')}.`;
  if (summary.failed.length > 0) {
    vscode.window.showWarningMessage(
      `${summaryText} First error: ${summary.failed[0].error}`
    );
  } else {
    const viewBtn = summary.imported.length > 0 ? 'View in Sidebar' : undefined;
    const choice = viewBtn
      ? await vscode.window.showInformationMessage(summaryText, viewBtn)
      : await vscode.window.showInformationMessage(summaryText);
    if (choice === viewBtn) {
      vscode.commands.executeCommand('threadweaver-threads.focus');
    }
  }

  return summary;
}

/**
 * Interactive command to assign or remap one or more threads to a target project/workspace.
 */
export async function runAssignProjectCommand(
  threads: ThreadMeta[],
  brainWatcher: BrainWatcher,
  storageService: StorageService
): Promise<boolean> {
  if (!threads || threads.length === 0) {
    return false;
  }

  const pick = await pickSingleTargetWorkspace(brainWatcher, {
    placeHolder:
      threads.length === 1
        ? `Assign "${threads[0].title}" to project...`
        : `Assign ${threads.length} selected thread(s) to project...`,
    includeKeepOriginal: false,
    extraOptions: [
      {
        label: '$(clear-all) Reset to Automatic Workspace Detection',
        description: 'Clear manual/imported project assignment override',
        extraId: 'reset-auto',
      },
    ],
  });

  if (pick.cancelled) {
    return false;
  }

  const isReset = pick.extraId === 'reset-auto';
  const targetWs = isReset ? undefined : pick.workspace;

  for (const thread of threads) {
    await storageService.setThreadWorkspace(thread.id, targetWs);

    // Sync persisted metadata files on disk if they exist (e.g. thread_meta.json / manifest.json)
    const threadDir = thread.threadPath || path.join(brainWatcher.getPrimaryBrainDirectory(), thread.id);
    for (const metaFile of ['thread_meta.json', 'manifest.json']) {
      const metaPath = path.join(threadDir, metaFile);
      if (!fs.existsSync(metaPath)) {
        continue;
      }
      try {
        const parsed = JSON.parse(fs.readFileSync(metaPath, 'utf8'));
        if (parsed && typeof parsed === 'object') {
          if (isReset) {
            delete parsed.workspaceRemapped;
          } else {
            parsed.workspace = targetWs ?? null;
            parsed.workspaceRemapped = true;
            if (metaFile === 'thread_meta.json') {
              parsed.workspaceUri = targetWs ? targetWs.uri : undefined;
            }
          }
          fs.writeFileSync(metaPath, JSON.stringify(parsed, null, 2), 'utf8');
        }
      } catch {
        // Best-effort sync of disk metadata
      }
    }
  }

  await brainWatcher.refresh();

  const label = isReset
    ? 'automatic detection'
    : targetWs
    ? `"${targetWs.name}"`
    : 'Unassigned / General';
  vscode.window.showInformationMessage(
    `ThreadWeaver: Assigned ${threads.length} thread(s) to ${label}.`
  );
  return true;
}
