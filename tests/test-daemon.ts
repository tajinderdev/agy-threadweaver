import * as path from 'path';
import * as fs from 'fs';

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
import { ProxyConfigManager } from '../src/client/proxyConfig';

function assert(condition: boolean, message: string) {
  if (!condition) {
    console.error(`❌ Assertion Failed: ${message}`);
    process.exit(1);
  }
  console.log(`  ✅ ${message}`);
}

async function runDaemonClientTests() {
  console.log('\n🧪 Running UCM Daemon Client & Local IPC Tests...\n');

  const mockContext: any = {
    asAbsolutePath: (rel: string) => path.join(workspaceRoot, rel),
    environmentVariableCollection: {
      entries: new Map<string, string>(),
      description: '',
      replace: function (key: string, val: string) {
        this.entries.set(key, val);
      },
      clear: function () {
        this.entries.clear();
      },
    },
    subscriptions: [],
  };

  const client = new DaemonClient(mockContext);
  const proxyManager = new ProxyConfigManager(mockContext, client);

  // 1. Test binary resolution
  const binPath = client.resolveBinaryPath();
  console.log(`  Resolved binary path: ${binPath}`);
  assert(binPath !== null, 'Daemon binary path resolved');
  assert(fs.existsSync(binPath!), 'Resolved binary path exists on disk');

  // 2. Test Proxy environment variable injection
  proxyManager.applyTerminalProxyEnvironment();
  const envMap = mockContext.environmentVariableCollection.entries;
  assert(
    envMap.get('ANTHROPIC_BASE_URL') === `http://127.0.0.1:${client.proxyPort}/v1/anthropic`,
    'ANTHROPIC_BASE_URL correctly mapped'
  );
  assert(
    envMap.get('OPENAI_BASE_URL') === `http://127.0.0.1:${client.proxyPort}/v1`,
    'OPENAI_BASE_URL correctly mapped'
  );
  assert(
    envMap.get('UCM_PROXY_PORT') === String(client.proxyPort),
    'UCM_PROXY_PORT correctly mapped'
  );

  // Clear environment
  proxyManager.clearTerminalProxyEnvironment();
  assert(envMap.size === 0, 'Terminal proxy environment cleared');

  // 3. Test Daemon lifecycle (start, ping, status, stop)
  console.log('  Spawning ucm-core daemon via DaemonClient...');
  const started = await client.start();
  assert(started === true, 'DaemonClient.start() succeeded');
  assert(client.running === true, 'client.running is true');

  // 4. Test Health & Status IPC
  const healthy = await client.pingHealth();
  assert(healthy === true, 'Daemon /health endpoint verified healthy');

  const status = await client.getStatus();
  assert(status !== null, 'Status retrieved from /status');
  assert(status!.running === true, 'status.running reported true');
  assert(status!.port === client.proxyPort, 'status.port matches client.proxyPort');
  console.log(`  Reported PID: ${status!.pid}, Port: ${status!.port}`);

  // 5. Test Clean Shutdown
  console.log('  Stopping ucm-core daemon...');
  await client.stop();
  assert(client.running === false, 'client.running is false after stop');

  const afterHealth = await client.pingHealth();
  assert(afterHealth === false, 'Daemon is offline after stop');

  client.dispose();
  console.log('\n🎉 ALL UCM DAEMON CLIENT & LOCAL IPC TESTS PASSED SUCCESSFULLY!\n');
}

runDaemonClientTests().catch((err) => {
  console.error('❌ Daemon test failed:', err);
  process.exit(1);
});
