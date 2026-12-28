import * as assert from 'assert';
import { ChildProcess, execFileSync, spawn } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';

const REPO_ROOT = path.resolve(__dirname, '..', '..');
const BIN_NAME = process.platform === 'win32' ? 'ucm-core.exe' : 'ucm-core';
const BIN_PATH = path.join(REPO_ROOT, 'bin', BIN_NAME);
const SMOKE_PORT = 43199;
const BASE_URL = `http://127.0.0.1:${SMOKE_PORT}`;

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function runCli(args: string[]): string {
  return execFileSync(BIN_PATH, args, {
    encoding: 'utf-8',
    timeout: 15000,
    windowsHide: true,
  });
}

async function waitForHealth(child: ChildProcess, timeoutMs = 10000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      throw new Error(`ucm-core exited prematurely with code ${child.exitCode}`);
    }
    try {
      const res = await fetch(`${BASE_URL}/health`);
      if (res.ok) {
        return;
      }
    } catch {
      // Daemon still starting up
    }
    await sleep(150);
  }
  throw new Error(`Timed out waiting for ${BASE_URL}/health after ${timeoutMs}ms`);
}

async function waitForUnreachable(timeoutMs = 5000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      await fetch(`${BASE_URL}/health`);
      await sleep(150);
    } catch {
      return;
    }
  }
  throw new Error(`${BASE_URL}/health remained reachable after stop`);
}

async function postJson<T>(endpoint: string, body: unknown): Promise<{ status: number; data: T }> {
  const res = await fetch(`${BASE_URL}${endpoint}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
  const data = (await res.json()) as T;
  return { status: res.status, data };
}

async function getJson<T>(endpoint: string): Promise<{ status: number; data: T }> {
  const res = await fetch(`${BASE_URL}${endpoint}`);
  const data = (await res.json()) as T;
  return { status: res.status, data };
}

async function runCoreSmokeTest(): Promise<void> {
  console.log('\n🧪 Running Black-Box Smoke Test against bundled bin/ucm-core.exe...\n');

  assert.ok(fs.existsSync(BIN_PATH), `Bundled binary must exist at ${BIN_PATH}`);

  // 1. CLI --version and --help
  const versionOut = runCli(['--version']).trim();
  assert.ok(versionOut.includes('ucm-core'), `Unexpected --version output: ${versionOut}`);
  console.log(`  ✅ --version: ${versionOut}`);

  const helpOut = runCli(['--help']);
  for (const subcmd of ['start', 'stop', 'status', 'health', 'init']) {
    assert.ok(helpOut.includes(subcmd), `--help missing subcommand: ${subcmd}`);
  }
  console.log('  ✅ --help lists expected subcommands');

  // Create isolated temporary directory for daemon state
  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ucm-smoke-'));
  let daemonProc: ChildProcess | null = null;
  let daemonStderr = '';

  try {
    // 2. --json init in isolated --dir
    const initRaw = runCli(['--dir', tempDir, '--port', String(SMOKE_PORT), '--json', 'init']);
    const initJson = JSON.parse(initRaw) as { initialized: boolean; db_path?: string };
    assert.strictEqual(initJson.initialized, true, 'init JSON should report initialized: true');
    assert.ok(
      fs.existsSync(path.join(tempDir, 'store', 'ucm_graph.sqlite')),
      'init should create store/ucm_graph.sqlite'
    );
    assert.ok(fs.existsSync(path.join(tempDir, 'token')), 'init should create token file');
    console.log('  ✅ --json init created store/ucm_graph.sqlite and token');

    // 3. Start daemon in foreground against isolated --dir and dedicated --port
    daemonProc = spawn(
      BIN_PATH,
      ['--dir', tempDir, '--port', String(SMOKE_PORT), 'start', '--foreground'],
      {
        stdio: ['ignore', 'pipe', 'pipe'],
        windowsHide: true,
      }
    );
    daemonProc.stderr?.on('data', (chunk) => {
      daemonStderr += chunk.toString();
    });

    await waitForHealth(daemonProc);
    console.log(`  ✅ start --foreground listening on ${BASE_URL}`);

    // 4. GET /health & GET /status
    const health = await getJson<{ status: string; service?: string }>('/health');
    assert.strictEqual(health.status, 200, '/health should return 200');
    assert.strictEqual(health.data.status, 'healthy', '/health status should be healthy');
    console.log('  ✅ GET /health -> 200 (status: healthy)');

    const status = await getJson<{ running: boolean; database_healthy: boolean }>('/status');
    assert.strictEqual(status.status, 200, '/status should return 200');
    assert.strictEqual(status.data.running, true, '/status running should be true');
    assert.strictEqual(status.data.database_healthy, true, '/status database_healthy should be true');
    console.log('  ✅ GET /status -> 200 (running: true, database_healthy: true)');

    // 5. Surgery routes: mask, edit, rewind
    const maskRes = await postJson<{ success: boolean; outbound_state: string }>(
      '/v1/surgery/mask',
      { node_id: 'smoke_n1', masked: true }
    );
    assert.strictEqual(maskRes.status, 200);
    assert.strictEqual(maskRes.data.success, true);
    assert.strictEqual(maskRes.data.outbound_state, 'MASKED');
    console.log('  ✅ POST /v1/surgery/mask -> 200 (outbound_state: MASKED)');

    const editRes = await postJson<{ success: boolean; outbound_state: string }>(
      '/v1/surgery/edit',
      { node_id: 'smoke_n1', text: 'smoke edited prompt' }
    );
    assert.strictEqual(editRes.status, 200);
    assert.strictEqual(editRes.data.success, true);
    assert.strictEqual(editRes.data.outbound_state, 'EDITED');
    console.log('  ✅ POST /v1/surgery/edit -> 200 (outbound_state: EDITED)');

    const rewindRes = await postJson<{ success: boolean; active_head_node_id: string }>(
      '/v1/surgery/rewind',
      { session_id: 'smoke_sess', node_id: 'smoke_n1' }
    );
    assert.strictEqual(rewindRes.status, 200);
    assert.strictEqual(rewindRes.data.success, true);
    assert.strictEqual(rewindRes.data.active_head_node_id, 'smoke_n1');
    console.log('  ✅ POST /v1/surgery/rewind -> 200 (active_head_node_id: smoke_n1)');

    // 6. Proxy /v1/messages (Path A injection)
    const msgRes = await postJson<{ status: string }>(
      '/v1/messages',
      {
        model: 'claude-3-5-sonnet-20241022',
        messages: [{ role: 'user', content: 'Hello' }],
      }
    );
    assert.strictEqual(msgRes.status, 200);
    assert.strictEqual(msgRes.data.status, 'injected_path_a');
    console.log('  ✅ POST /v1/messages -> 200 (status: injected_path_a)');

    // 7. Telemetry /v1/telemetry/smoke_sess
    const telRes = await getJson<{ telemetry: { health_status: string } }>('/v1/telemetry/smoke_sess');
    assert.strictEqual(telRes.status, 200);
    assert.ok(telRes.data.telemetry, 'telemetry object should be present');
    assert.ok(
      ['LIGHT', 'MODERATE', 'HEAVY'].includes(telRes.data.telemetry.health_status),
      `Unexpected telemetry.health_status: ${telRes.data.telemetry.health_status}`
    );
    console.log(`  ✅ GET /v1/telemetry/smoke_sess -> 200 (health_status: ${telRes.data.telemetry.health_status})`);

    // 8. --json stop and verify unreachable
    const stopRaw = runCli(['--dir', tempDir, '--port', String(SMOKE_PORT), '--json', 'stop']);
    const stopJson = JSON.parse(stopRaw) as { stopped: boolean };
    assert.strictEqual(stopJson.stopped, true, 'stop JSON should report stopped: true');

    await waitForUnreachable();
    console.log('  ✅ --json stop -> stopped: true and /health unreachable');
  } catch (err) {
    if (daemonStderr.trim()) {
      console.error('Daemon stderr:\n', daemonStderr);
    }
    throw err;
  } finally {
    if (daemonProc && daemonProc.exitCode === null) {
      try {
        runCli(['--dir', tempDir, '--port', String(SMOKE_PORT), '--json', 'stop']);
      } catch {
        // Fallback hard kill
      }
      if (daemonProc.exitCode === null) {
        daemonProc.kill();
      }
    }
    fs.rmSync(tempDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  }

  console.log('\n🎉 BUNDLED bin/ucm-core.exe SMOKE TEST PASSED SUCCESSFULLY!\n');
}

runCoreSmokeTest().catch((err) => {
  console.error('❌ Core smoke test failed:', err);
  process.exit(1);
});
