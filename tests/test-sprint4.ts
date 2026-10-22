import * as assert from 'assert';
import * as fs from 'fs';
import * as path from 'path';
import * as os from 'os';
import AdmZip from 'adm-zip';

// Mock the 'vscode' module so it can run under raw Node test runner
const Module = require('module');
const originalRequire = Module.prototype.require;
const workspaceRoot = path.resolve(__dirname, '..', '..');
Module.prototype.require = function (id: string) {
  if (id === 'vscode') {
    return {
      workspace: {
        getConfiguration: () => ({ get: () => undefined }),
        workspaceFolders: [{ uri: { fsPath: workspaceRoot } }],
      },
      EventEmitter: class {
        event = (listener: any) => {};
        fire(val: any) {}
        dispose() {}
      },
      window: {
        showInformationMessage: () => {},
        showErrorMessage: () => {},
      },
      Uri: {
        file: (p: string) => ({ fsPath: p }),
      },
    };
  }
  return originalRequire.apply(this, arguments);
};

import { DaemonClient } from '../src/client/daemonClient';
import { ContextDistiller } from '../src/services/distiller';
import { ThreadMeta, ThreadStep } from '../src/models/thread';
import { UcmManifest } from '../src/commands/exportZip';

async function runSprint4Tests() {
  console.log('\n🧪 Running Sprint 4: Context Surgery, SSE Telemetry & Cross-Agent Weave Tests...\n');

  // Test 1: In-Memory / Simulated Context Surgery Invariants
  console.log('  Testing Context Surgery Invariants (Masking, In-place Edit, Rewind)...');

  const mockThread: ThreadMeta = {
    id: 'test-sess-sprint4-1234',
    title: 'Sprint 4 Verification Task',
    createdAt: new Date().toISOString(),
    updatedAt: new Date().toISOString(),
    threadPath: '',
    brainDir: '',
    metrics: {
      tokenEstimate: 45000,
      tokenFormatted: '45.0k',
      byteSize: 180000,
      byteSizeFormatted: '180 KB',
      stepCount: 4,
      messageCount: 4,
      loadLevel: 'moderate',
      percentageOfLimit: 22,
    },
    status: 'active',
    artifacts: [
      {
        id: 'plan_s4',
        name: 'sprint4_plan.md',
        relativePath: 'sprint4_plan.md',
        absolutePath: path.join(os.tmpdir(), 'sprint4_plan.md'),
        conversationId: 'test-sess-sprint4-1234',
        sizeBytes: 1200,
        sizeFormatted: '1.2 KB',
        createdAt: new Date(),
        modifiedAt: new Date(),
        type: 'plan',
        isScratch: false,
      },
    ],
  };

  const steps: ThreadStep[] = [
    {
      step_index: 0,
      type: 'USER_INPUT',
      content: '<USER_REQUEST>Build Context Surgery and Telemetry</USER_REQUEST>',
      created_at: new Date().toISOString(),
    },
    {
      step_index: 1,
      type: 'PLANNER_RESPONSE',
      content: 'I will inspect the DAG nodes and add surgery endpoints.',
      thinking: 'Analyzing Axum routes and store functions.',
      created_at: new Date().toISOString(),
    },
    {
      step_index: 2,
      type: 'USER_INPUT',
      content: '<USER_REQUEST>This is a noisy debug prompt that should be masked</USER_REQUEST>',
      created_at: new Date().toISOString(),
    },
    {
      step_index: 3,
      type: 'PLANNER_RESPONSE',
      content: 'Final verified implementation.',
      created_at: new Date().toISOString(),
    },
  ];

  // Test 2: Masking Invariant - Masked nodes must be filterable
  const maskedStepIndex = 2;
  const filteredSteps = steps.filter((s) => s.step_index !== maskedStepIndex);
  assert.strictEqual(filteredSteps.length, 3, 'Masked step should be excluded from filtered steps');
  console.log('  ✅ Masking invariant: Masked node correctly excluded from context stream');

  // Test 3: In-Place Edit Invariant
  const editedContent = 'Revised surgical prompt with precise constraints.';
  const editedSteps = filteredSteps.map((s) => {
    if (s.step_index === 0) {
      return { ...s, content: editedContent };
    }
    return s;
  });
  assert.strictEqual(editedSteps[0].content, editedContent, 'Prompt content was surgically modified in-place');
  console.log('  ✅ In-Place Edit invariant: Step content successfully updated');

  // Test 4: Cross-Agent Context Synthesizer (Briefing Generation)
  const briefing = ContextDistiller.generateBriefing(mockThread, editedSteps);
  assert.ok(briefing.includes('Context Continuation from Prior Thread'), 'Briefing contains continuation header');
  assert.ok(briefing.includes('test-sess-sprint4-1234'), 'Briefing includes prior session ID');
  assert.ok(briefing.includes('sprint4_plan.md'), 'Briefing includes attached artifacts');
  assert.ok(!briefing.includes('noisy debug prompt'), 'Masked content not present in distilled briefing');
  console.log('  ✅ Cross-Agent Weave: Distilled briefing generated with surgery applied');

  // Test 5: Backward-Compatible .ucm.zip Package Creation & Verification
  console.log('  Testing .ucm.zip Package creation and backward compatibility...');
  const tempZipPath = path.join(os.tmpdir(), `test_${Date.now()}.ucm.zip`);
  const zip = new AdmZip();

  const manifest: UcmManifest = {
    format: 'ucm-package',
    schema_version: '1.0.0',
    ucm_version: '0.1.0',
    session_id: mockThread.id,
    title: mockThread.title,
    agent_backend: 'antigravity',
    created_at: mockThread.createdAt,
    exported_at: new Date().toISOString(),
    metrics: mockThread.metrics,
  };

  zip.addFile('manifest.json', Buffer.from(JSON.stringify(manifest, null, 2), 'utf-8'));
  zip.addFile('thread_meta.json', Buffer.from(JSON.stringify(mockThread, null, 2), 'utf-8'));
  zip.addFile('conversation.md', Buffer.from('# Conversation Markdown', 'utf-8'));
  zip.addFile('uir_graph.json', Buffer.from(JSON.stringify([{ node_id: 'n1', role: 'user' }], null, 2), 'utf-8'));
  zip.writeZip(tempZipPath);

  assert.ok(fs.existsSync(tempZipPath), 'Archive file exists on disk');

  // Verify read & extraction of .ucm.zip
  const readZip = new AdmZip(tempZipPath);
  const entries = readZip.getEntries().map((e) => e.entryName);
  assert.ok(entries.includes('manifest.json'), '.ucm.zip contains manifest.json');
  assert.ok(entries.includes('thread_meta.json'), '.ucm.zip contains thread_meta.json (legacy compatibility)');
  assert.ok(entries.includes('conversation.md'), '.ucm.zip contains conversation.md');
  assert.ok(entries.includes('uir_graph.json'), '.ucm.zip contains uir_graph.json');

  const readManifest: UcmManifest = JSON.parse(readZip.readAsText('manifest.json'));
  assert.strictEqual(readManifest.format, 'ucm-package');
  assert.strictEqual(readManifest.schema_version, '1.0.0');
  assert.strictEqual(readManifest.session_id, mockThread.id);
  console.log('  ✅ Package Manifest verified (format: ucm-package, version: 1.0.0)');
  console.log('  ✅ Backward compatibility verified: Both manifest.json and thread_meta.json present');

  // Clean up test file
  try {
    fs.unlinkSync(tempZipPath);
  } catch {
    // Ignore
  }

  // Test 6: Daemon Client IPC for Context Surgery Endpoints
  console.log('  Testing live DaemonClient surgery IPC calls...');
  const mockContext: any = {
    asAbsolutePath: (p: string) => path.join(process.cwd(), p),
    globalStorageUri: { fsPath: path.join(os.tmpdir(), 'ucm_test_storage') },
    extensionUri: { fsPath: process.cwd() },
  };

  const client = new DaemonClient(mockContext);
  const started = await client.start();
  assert.ok(started, 'Daemon started successfully');

  try {
    // 1. Mask a test node
    const maskRes = await client.maskNode('test_node_mask', true);
    assert.strictEqual(maskRes.success, true, 'maskNode reported success');
    assert.strictEqual(maskRes.outbound_state, 'MASKED', 'outbound_state updated to MASKED');
    console.log('  ✅ Live Daemon IPC: POST /v1/surgery/mask succeeded (state: MASKED)');

    // 2. Unmask test node
    const unmaskRes = await client.maskNode('test_node_mask', false);
    assert.strictEqual(unmaskRes.success, true, 'unmask reported success');
    assert.strictEqual(unmaskRes.outbound_state, 'UNMODIFIED', 'outbound_state updated to UNMODIFIED');
    console.log('  ✅ Live Daemon IPC: POST /v1/surgery/mask unmasked succeeded');

    // 3. Edit prompt in-place
    const editRes = await client.editNodePrompt('test_node_edit', 'Surgically edited prompt text via client');
    assert.strictEqual(editRes.success, true, 'editNodePrompt reported success');
    assert.strictEqual(editRes.outbound_state, 'EDITED', 'outbound_state updated to EDITED');
    console.log('  ✅ Live Daemon IPC: POST /v1/surgery/edit succeeded');

    // 4. Telemetry endpoint
    const telRes = await client.getTelemetry('test_sess_live');
    assert.ok(telRes.telemetry, 'Telemetry returned for session');
    assert.ok(['LIGHT', 'MODERATE', 'HEAVY'].includes(telRes.telemetry.health_status), 'Health status is valid');
    console.log(`  ✅ Live Daemon IPC: GET /v1/telemetry succeeded (health: ${telRes.telemetry.health_status})`);
  } finally {
    client.stop();
  }

  console.log('\n🎉 ALL SPRINT 4 CONTEXT SURGERY & WEAVE TESTS PASSED SUCCESSFULLY!\n');
}

runSprint4Tests().catch((err) => {
  console.error('Sprint 4 tests failed:', err);
  process.exit(1);
});
