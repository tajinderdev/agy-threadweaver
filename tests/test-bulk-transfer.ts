import * as assert from 'assert';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import AdmZip from 'adm-zip';

const testTempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'tw-bulk-test-'));
const sourceBrainDir = path.join(testTempRoot, 'brain-source');
const targetBrainDir = path.join(testTempRoot, 'brain-target');
fs.mkdirSync(sourceBrainDir, { recursive: true });
fs.mkdirSync(targetBrainDir, { recursive: true });

// Mock vscode before importing extension modules
const Module = require('module');
const originalRequire = Module.prototype.require;
let activeBrainDir = sourceBrainDir;

Module.prototype.require = function (id: string) {
  if (id === 'vscode') {
    return {
      workspace: {
        getConfiguration: () => ({
          get: (key: string, def?: any) => {
            if (key === 'brainPath') {
              return activeBrainDir;
            }
            return def;
          },
        }),
        workspaceFolders: [{ uri: { fsPath: path.join('D:', 'Work', 'alpha-app') } }],
      },
      EventEmitter: class {
        event = () => ({ dispose: () => {} });
        fire() {}
        dispose() {}
      },
      window: {
        showInformationMessage: () => undefined,
        showErrorMessage: () => undefined,
        showWarningMessage: () => undefined,
      },
      Uri: {
        file: (p: string) => ({ fsPath: p }),
      },
    };
  }
  return originalRequire.apply(this, arguments);
};

import { ThreadMeta } from '../src/models/thread';
import { BrainWatcher } from '../src/services/brainWatcher';
import { StorageService } from '../src/services/storageService';
import {
  collectZipFilesInDirectory,
  exportThreadsAsBundle,
  exportThreadsToProjectFolders,
  groupThreadsByProject,
  importArchivesBatch,
} from '../src/commands/bulkTransfer';
import { UcmBundleManifest, UcmManifest } from '../src/commands/exportZip';

function createMockExtensionContext() {
  const store = new Map<string, any>();
  return {
    extensionPath: path.resolve(__dirname, '..', '..'),
    globalState: {
      get: (k: string, def?: any) => (store.has(k) ? store.get(k) : def),
      update: async (k: string, v: any) => {
        store.set(k, v);
      },
    },
  } as any;
}

function seedThreadOnDisk(
  brainDir: string,
  id: string,
  title: string,
  workspace?: { path: string; name: string; isCurrent: boolean }
): ThreadMeta {
  const tDir = path.join(brainDir, id);
  const logsDir = path.join(tDir, '.system_generated', 'logs');
  const scratchDir = path.join(tDir, 'scratch');
  fs.mkdirSync(logsDir, { recursive: true });
  fs.mkdirSync(scratchDir, { recursive: true });

  const step = {
    step_index: 0,
    type: 'USER_INPUT',
    status: 'DONE',
    created_at: '2026-12-29T10:00:00.000Z',
    content: `<USER_REQUEST>${title}</USER_REQUEST>`,
  };
  fs.writeFileSync(path.join(logsDir, 'transcript.jsonl'), JSON.stringify(step) + '\n', 'utf8');

  const planPath = path.join(tDir, 'plan.md');
  fs.writeFileSync(planPath, `# Plan for ${title}\n`, 'utf8');

  const scratchFile = path.join(scratchDir, 'check.js');
  fs.writeFileSync(scratchFile, 'console.log("ok");\n', 'utf8');

  return {
    id,
    title,
    createdAt: '2026-12-29T10:00:00.000Z',
    updatedAt: '2026-12-29T10:05:00.000Z',
    threadPath: tDir,
    brainDir,
    status: 'completed',
    workspace: workspace
      ? {
          path: workspace.path,
          name: workspace.name,
          uri: `file:///${workspace.path.replace(/\\/g, '/')}`,
          isCurrent: workspace.isCurrent,
        }
      : undefined,
    metrics: {
      tokenEstimate: 1200,
      tokenFormatted: '1.2k',
      byteSize: 4800,
      byteSizeFormatted: '4.7 KB',
      stepCount: 1,
      messageCount: 1,
      loadLevel: 'light',
      percentageOfLimit: 1,
    },
    artifacts: [
      {
        id: `${id}_plan.md`,
        name: 'plan.md',
        relativePath: 'plan.md',
        absolutePath: planPath,
        conversationId: id,
        sizeBytes: 24,
        sizeFormatted: '24 B',
        createdAt: new Date(),
        modifiedAt: new Date(),
        type: 'plan',
        isScratch: false,
      },
      {
        id: `${id}_check.js`,
        name: 'check.js',
        relativePath: path.join('scratch', 'check.js'),
        absolutePath: scratchFile,
        conversationId: id,
        sizeBytes: 20,
        sizeFormatted: '20 B',
        createdAt: new Date(),
        modifiedAt: new Date(),
        type: 'code',
        isScratch: true,
      },
    ],
  };
}

async function runBulkTransferTests() {
  console.log('\n🧪 Running Project-Wise Bulk Export & Import Tests...\n');

  const sourceCtx = createMockExtensionContext();
  const sourceStorage = new StorageService(sourceCtx);
  const sourceWatcher = new BrainWatcher(sourceCtx, sourceStorage);

  const t1 = seedThreadOnDisk(sourceBrainDir, 'sess-alpha-1', 'Alpha Architecture', {
    path: 'D:\\Work\\alpha-app',
    name: 'alpha-app',
    isCurrent: true,
  });
  const t2 = seedThreadOnDisk(sourceBrainDir, 'sess-beta-1', 'Beta Service One', {
    path: 'D:\\Work\\team-a\\webapp',
    name: 'webapp',
    isCurrent: false,
  });
  const t3 = seedThreadOnDisk(sourceBrainDir, 'sess-beta-2', 'Beta Service Two (Same Folder Name)', {
    path: 'D:\\Work\\team-b\\webapp',
    name: 'webapp',
    isCurrent: false,
  });
  const t4 = seedThreadOnDisk(sourceBrainDir, 'sess-unassigned-1', 'General Scratch Chat');

  await sourceStorage.setThreadTitle(t1.id, 'Alpha Renamed Title');
  await sourceStorage.togglePin(t1.id);

  // 1. Test project grouping & slug collision disambiguation
  const groups = groupThreadsByProject([t3, t4, t2, t1]);
  assert.strictEqual(groups.length, 4, 'Should split into 4 distinct project groups');
  assert.strictEqual(groups[0].name, 'alpha-app', 'Current workspace must sort first');
  assert.strictEqual(groups[3].slug, '_unassigned', 'Unassigned group must sort last');
  const webappSlugs = groups.filter((g) => g.name === 'webapp').map((g) => g.slug);
  assert.strictEqual(new Set(webappSlugs).size, 2, 'Colliding project basenames must get distinct slugs');
  console.log('  ✅ Project grouping & slug disambiguation passed');

  // 2. Test Single Bundle (.ucm-bundle.zip) export
  const bundlePath = path.join(testTempRoot, 'project_backup.ucm-bundle.zip');
  const bundleRes = await exportThreadsAsBundle([t1, t2, t3, t4], bundlePath, sourceWatcher, {
    storageService: sourceStorage,
  });
  assert.strictEqual(bundleRes.cancelled, false);
  assert.strictEqual(bundleRes.totalThreads, 4);
  assert.strictEqual(bundleRes.projectCount, 4);
  assert.ok(fs.existsSync(bundlePath), 'Bundle zip file exists on disk');

  const bundleZip = new AdmZip(bundlePath);
  const bundleManifest: UcmBundleManifest = JSON.parse(bundleZip.readAsText('bundle_manifest.json'));
  assert.strictEqual(bundleManifest.format, 'ucm-bundle');
  assert.strictEqual(bundleManifest.total_threads, 4);
  assert.strictEqual(bundleManifest.projects.length, 4);

  // Verify nested archive preserves workspace & overrides
  const alphaEntry = bundleManifest.projects.find((p) => p.name === 'alpha-app')!;
  const innerBytes = bundleZip.getEntry(alphaEntry.threads[0].archive_path)!.getData();
  const innerZip = new AdmZip(innerBytes);
  const innerManifest: UcmManifest = JSON.parse(innerZip.readAsText('manifest.json'));
  assert.strictEqual(innerManifest.workspace?.name, 'alpha-app');
  assert.strictEqual(innerManifest.overrides?.customTitle, 'Alpha Renamed Title');
  assert.strictEqual(innerManifest.overrides?.pinned, true);
  console.log('  ✅ Single .ucm-bundle.zip export structure & metadata verified');

  // 3. Test Project-Wise Folder Tree export
  const foldersDir = path.join(testTempRoot, 'folder-export');
  const folderRes = await exportThreadsToProjectFolders([t1, t2, t4], foldersDir, sourceWatcher, {
    storageService: sourceStorage,
  });
  assert.strictEqual(folderRes.totalThreads, 3);
  assert.strictEqual(folderRes.projectCount, 3);
  assert.ok(fs.existsSync(path.join(foldersDir, 'alpha-app', 'project_meta.json')));
  assert.ok(fs.existsSync(path.join(foldersDir, '_unassigned', 'project_meta.json')));
  const discoveredZips = collectZipFilesInDirectory(foldersDir);
  assert.strictEqual(discoveredZips.length, 3, 'Should recursively find 3 .ucm.zip files');
  console.log('  ✅ Project-wise folder tree export & recursive zip discovery verified');

  // 4. Test Bulk Import from .ucm-bundle.zip into clean target brain directory
  activeBrainDir = targetBrainDir;
  const targetCtx = createMockExtensionContext();
  const targetStorage = new StorageService(targetCtx);
  const targetWatcher = new BrainWatcher(targetCtx, targetStorage);

  const nonUcmZipPath = path.join(testTempRoot, 'random.zip');
  const nonUcmZip = new AdmZip();
  nonUcmZip.addFile('hello.txt', Buffer.from('not a thread', 'utf8'));
  nonUcmZip.writeZip(nonUcmZipPath);

  const importSummary = await importArchivesBatch([bundlePath, nonUcmZipPath], targetWatcher, {
    storageService: targetStorage,
  });
  assert.strictEqual(importSummary.imported.length, 4, 'All 4 threads from bundle imported');
  assert.strictEqual(importSummary.ignored.length, 1, 'Non-UCM zip ignored gracefully');
  assert.strictEqual(importSummary.failed.length, 0);

  // Verify BrainWatcher restored workspace + title + overrides
  const importedAlpha = targetWatcher.getThread('sess-alpha-1');
  assert.ok(importedAlpha, 'Imported alpha thread indexed by BrainWatcher');
  assert.strictEqual(importedAlpha!.title, 'Alpha Renamed Title', 'Custom title override restored');
  assert.strictEqual(importedAlpha!.pinned, true, 'Pinned override restored');
  assert.strictEqual(importedAlpha!.workspace?.name, 'alpha-app', 'Workspace restored without SQLite');
  assert.ok(fs.existsSync(path.join(targetBrainDir, 'sess-alpha-1', 'scratch', 'check.js')));
  console.log('  ✅ Bulk bundle import + workspace/override preservation verified');

  // 5. Test Conflict Policies (skip and copy)
  const skipSummary = await importArchivesBatch(discoveredZips, targetWatcher, {
    storageService: targetStorage,
    resolveConflict: async () => 'skip-all',
  });
  assert.strictEqual(skipSummary.imported.length, 0);
  assert.strictEqual(skipSummary.skipped.length, 3, 'All existing threads skipped under skip-all');

  const copySummary = await importArchivesBatch([discoveredZips[0]], targetWatcher, {
    storageService: targetStorage,
    resolveConflict: async () => 'copy',
  });
  assert.strictEqual(copySummary.imported.length, 1);
  assert.ok(copySummary.imported[0].threadId.includes('_copy_'), 'Copy conflict creates suffixed thread ID');
  assert.ok(targetWatcher.getThread(copySummary.imported[0].threadId), 'Cloned thread appears in BrainWatcher');
  console.log('  ✅ Conflict policies (skip-all & copy) verified');

  sourceWatcher.dispose();
  targetWatcher.dispose();
  fs.rmSync(testTempRoot, { recursive: true, force: true });
  console.log('\n🎉 All Project-Wise Bulk Export & Import Tests Passed!\n');
}

runBulkTransferTests().catch((err) => {
  console.error('❌ Bulk Transfer Tests Failed:', err);
  try {
    fs.rmSync(testTempRoot, { recursive: true, force: true });
  } catch {}
  process.exit(1);
});
